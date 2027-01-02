//! Runs the provider client against a local server that misbehaves the way a real one can.

use std::{sync::Arc, time::Duration};

use futures::{SinkExt, StreamExt};
use indus_market_data::{
    config::{AlpacaConfig, FeedLimits},
    event::NormalizedEvent,
    health::ServiceHealth,
    metrics::Metrics,
    provider,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

const SUBSCRIBED: &str = r#"[{"T":"subscription","quotes":["AAPL"],"bars":["AAPL"]}]"#;
const QUOTE: &str =
    r#"{"T":"q","S":"AAPL","t":"2026-08-05T12:00:00Z","bp":1,"ap":2,"bs":1,"as":1}"#;
const MALFORMED: &str = r#"{"T":"q","S":"AAPL","t":"2026-08-05T12:00:00Z","ap":2,"bs":1,"as":1}"#;

type Socket = WebSocketStream<TcpStream>;

struct Client {
    listener: TcpListener,
    events: mpsc::Receiver<NormalizedEvent>,
    health: Arc<ServiceHealth>,
    metrics: Metrics,
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<(), provider::ProviderError>>,
}

impl Client {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let health = Arc::new(ServiceHealth::default());
        let metrics = Metrics::new().unwrap();
        let (sender, events) = mpsc::channel(16);
        let (stop, shutdown) = watch::channel(false);
        let config = AlpacaConfig {
            enabled: true,
            api_key: Some("test".into()),
            secret_key: Some("test".into()),
            stock_ws_url: url.clone(),
            crypto_ws_url: url,
            symbols: vec!["AAPL".into()],
            limits: FeedLimits {
                subscribe: Duration::from_millis(500),
                ping_interval: Duration::from_millis(100),
                silence: Duration::from_millis(500),
                stable: Duration::from_secs(60),
            },
        };
        let task = tokio::spawn(provider::run(
            config,
            sender,
            health.clone(),
            metrics.clone(),
            shutdown,
        ));
        Self {
            listener,
            events,
            health,
            metrics,
            stop,
            task,
        }
    }

    /// Accepts the next connection and reads its sign-in and subscription requests.
    async fn accept(&self) -> Socket {
        let (stream, _) = timeout(Duration::from_secs(10), self.listener.accept())
            .await
            .expect("the client should connect")
            .unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        for _ in 0..2 {
            assert!(matches!(socket.next().await, Some(Ok(Message::Text(_)))));
        }
        socket
    }

    async fn event(&mut self) -> NormalizedEvent {
        timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("an event should arrive")
            .unwrap()
    }

    async fn finish(self) {
        self.stop.send(true).unwrap();
        timeout(Duration::from_secs(5), self.task)
            .await
            .expect("the client should stop")
            .unwrap()
            .unwrap();
    }
}

/// Answers pings until the client closes the connection.
fn serve(mut socket: Socket) -> JoinHandle<()> {
    tokio::spawn(async move { while let Some(Ok(_)) = socket.next().await {} })
}

#[tokio::test]
async fn a_refused_feed_is_reported_and_retried() {
    let mut client = Client::start().await;
    let mut refused = client.accept().await;
    assert_eq!(client.health.disconnected_feeds(), 1);
    refused
        .send(Message::text(
            r#"[{"T":"error","code":406,"msg":"connection limit exceeded"}]"#,
        ))
        .await
        .unwrap();

    // The refusing server keeps its connection open, so only the message can end it.
    let mut accepted = client.accept().await;
    assert_eq!(client.health.disconnected_feeds(), 1);
    accepted.send(Message::text(SUBSCRIBED)).await.unwrap();
    accepted
        .send(Message::text(format!("[{QUOTE}]")))
        .await
        .unwrap();
    client.event().await;
    assert_eq!(client.health.disconnected_feeds(), 0);
    let _server = serve(accepted);
    client.finish().await;
}

#[tokio::test]
async fn a_subscription_that_is_never_confirmed_is_retried() {
    let client = Client::start().await;
    let _unconfirmed = serve(client.accept().await);
    let _server = serve(client.accept().await);
    assert_eq!(client.health.disconnected_feeds(), 1);
    client.finish().await;
}

#[tokio::test]
async fn a_connection_that_stops_answering_is_replaced() {
    let client = Client::start().await;
    let mut silent = client.accept().await;
    silent.send(Message::text(SUBSCRIBED)).await.unwrap();
    // This side stays open without reading, so pings are never answered.
    let _server = serve(client.accept().await);
    assert_eq!(client.health.disconnected_feeds(), 1);
    drop(silent);
    client.finish().await;
}

#[tokio::test]
async fn a_quiet_feed_that_answers_pings_stays_connected() {
    let client = Client::start().await;
    let mut quiet = client.accept().await;
    quiet.send(Message::text(SUBSCRIBED)).await.unwrap();
    let _server = serve(quiet);
    let reconnected = timeout(Duration::from_millis(1500), client.listener.accept()).await;
    assert!(reconnected.is_err());
    assert_eq!(client.health.disconnected_feeds(), 0);
    client.finish().await;
}

#[tokio::test]
async fn a_malformed_event_is_skipped_without_losing_the_connection() {
    let mut client = Client::start().await;
    let mut socket = client.accept().await;
    socket.send(Message::text(SUBSCRIBED)).await.unwrap();
    socket
        .send(Message::text(format!("[{MALFORMED},{QUOTE}]")))
        .await
        .unwrap();
    assert_eq!(client.event().await.symbol(), "AAPL");
    assert_eq!(client.metrics.malformed.get(), 1);
    assert_eq!(client.metrics.upstream_reconnects.get(), 0);
    let _server = serve(socket);
    client.finish().await;
}
