use std::{pin::pin, sync::Arc, time::Duration};

use chrono::Utc;
use indus_market_data::{
    auth::JwtAuthenticator,
    config::{Config, EventTransport},
    direct::{PostgresPublisher, run_journal_fanout},
    health::ServiceHealth,
    http::{AppState, router},
    kafka::{EventPublisher, KafkaPublisher, run_consumer},
    metrics::Metrics,
    persistence::PostgresStore,
    provider,
    streaming::{FANOUT_YIELD, StreamHub, StreamLimits},
};
use tokio::{
    signal,
    sync::{mpsc, watch},
    task::JoinSet,
    time,
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

/// Normalized events held while a batch is being published. A full queue pauses the provider reader.
const INGEST_QUEUE: usize = 1024;
/// A batch waits up to `BATCH_LINGER` to reach `BATCH_TARGET`, and takes up to `BATCH_MAX` events
/// when they are already queued, so a backlog is cleared in fewer transactions.
const BATCH_TARGET: usize = 100;
const BATCH_MAX: usize = 500;
const BATCH_LINGER: Duration = Duration::from_millis(10);
/// Less than the time the container is given to stop.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(20);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let config = Config::from_env()?;
    let metrics = Metrics::new()?;
    let health = Arc::new(ServiceHealth::default());
    health.set_postgres_transport(config.event_transport == EventTransport::Postgres);

    let store = Arc::new(PostgresStore::connect(&config.database_url).await?);
    store.ping().await?;
    // Events still have a default partition to go to, so this must not keep live prices down.
    if let Err(error) = store.ensure_partitions().await {
        warn!(%error, "partition maintenance failed");
    }
    // The age continues across restarts, so a service that keeps restarting still raises the alarm.
    let last_stored = store.last_stored_at().await?.unwrap_or_else(Utc::now);
    metrics.last_stored.set(last_stored.timestamp());
    health.set_database_ready(true);
    let publisher: Arc<dyn EventPublisher> = match config.event_transport {
        EventTransport::Kafka => Arc::new(KafkaPublisher::new(
            config.kafka.as_ref().expect("Kafka configuration"),
        )?),
        EventTransport::Postgres => {
            Arc::new(PostgresPublisher::new(store.clone(), metrics.clone()))
        }
    };
    health.set_kafka_ready(config.event_transport == EventTransport::Kafka);
    let authenticator = Arc::new(JwtAuthenticator::new(&config.auth).await?);
    let hub = Arc::new(StreamHub::new(
        config.stream.buffer_capacity,
        config.stream.replay_capacity,
        config.stream.stale_after,
    ));
    let limits = StreamLimits::new(
        config.stream.max_per_user,
        config.stream.max_global,
        metrics.clone(),
    );
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let state = AppState {
        authenticator,
        hub: hub.clone(),
        limits,
        health: health.clone(),
        metrics: metrics.clone(),
        heartbeat: config.stream.heartbeat,
        shutdown: shutdown_rx.clone(),
    };
    let app = router(state, &config.allowed_origins)?;
    let listener = tokio::net::TcpListener::bind(config.bind_addr).await?;

    let (event_tx, mut event_rx) = mpsc::channel(INGEST_QUEUE);
    metrics
        .ingest_queue_capacity
        .set(event_rx.max_capacity() as i64);
    let mut tasks: JoinSet<Result<(), provider::ProviderError>> = JoinSet::new();

    tasks.spawn(provider::run(
        config.alpaca.clone(),
        event_tx,
        health.clone(),
        metrics.clone(),
        shutdown_rx.clone(),
    ));
    let consumer_store = store.clone();
    let consumer_config = config.kafka.clone();
    let event_transport = config.event_transport;
    let replay_capacity = config.stream.replay_capacity;
    let consumer_hub = hub.clone();
    let consumer_metrics = metrics.clone();
    let consumer_health = health.clone();
    let consumer_shutdown = shutdown_rx.clone();
    tasks.spawn(async move {
        let mut consumer_shutdown = consumer_shutdown;
        loop {
            match event_transport {
                EventTransport::Kafka => {
                    match run_consumer(
                        consumer_config.clone().expect("Kafka configuration"),
                        consumer_store.clone(), consumer_metrics.clone(),
                        consumer_health.clone(), consumer_shutdown.clone(),
                    ).await {
                        Ok(()) if *consumer_shutdown.borrow() => return Ok(()),
                        Ok(()) => warn!("Kafka consumer exited; restarting"),
                        Err(error) => warn!(%error, "Kafka consumer failed; restarting without committing a later offset"),
                    }
                }
                EventTransport::Postgres => {
                    match run_journal_fanout(
                        consumer_store.clone(), consumer_hub.clone(), consumer_health.clone(),
                        consumer_metrics.clone(), replay_capacity, consumer_shutdown.clone(),
                    ).await {
                        Ok(()) if *consumer_shutdown.borrow() => return Ok(()),
                        Ok(()) => warn!("PostgreSQL journal fanout exited; restarting"),
                        Err(error) => warn!(%error, "PostgreSQL journal fanout failed; restarting"),
                    }
                }
            }
            consumer_health.set_kafka_ready(false);
            tokio::select! {
                _ = time::sleep(Duration::from_secs(1)) => {},
                changed = consumer_shutdown.changed() => {
                    if changed.is_err() || *consumer_shutdown.borrow() { return Ok(()); }
                }
            }
        }
    });

    let pipeline_hub = hub.clone();
    let direct_transport = config.event_transport == EventTransport::Postgres;
    let pipeline_metrics = metrics.clone();
    let pipeline_publisher = publisher.clone();
    let mut pipeline_shutdown = shutdown_rx.clone();
    tasks.spawn(async move {
        loop {
            // The provider closes the channel when it stops, so events it queued are still stored.
            let Some(first) = event_rx.recv().await else {
                return Ok(());
            };
            let mut batch = vec![first];
            let deadline = time::Instant::now() + BATCH_LINGER;
            while batch.len() < BATCH_TARGET {
                let room = BATCH_MAX - batch.len();
                match time::timeout_at(deadline, event_rx.recv_many(&mut batch, room)).await {
                    Ok(received) if received > 0 => {}
                    _ => break,
                }
            }
            pipeline_metrics.ingest_queue_depth.set(event_rx.len() as i64);
            pipeline_metrics.publish_batch_size.observe(batch.len() as f64);
            pipeline_metrics.ingested.inc_by(batch.len() as u64);
            loop {
                let timer = pipeline_metrics.publish_duration_seconds.start_timer();
                let outcome = pipeline_publisher.publish(&batch).await;
                timer.observe_duration();
                match outcome {
                    Ok(()) => break,
                    Err(error) => {
                        pipeline_metrics.publish_retries.inc();
                        error!(%error, count = batch.len(), "publish failed; batch retained for retry");
                        tokio::select! {
                            _ = time::sleep(Duration::from_secs(1)) => {},
                            changed = pipeline_shutdown.changed() => {
                                if changed.is_err() || *pipeline_shutdown.borrow() {
                                    return Err(provider::ProviderError::Connection("shutdown before event persistence acknowledged retained batch".into()));
                                }
                            }
                        }
                    }
                }
            }
            pipeline_metrics.published.inc_by(batch.len() as u64);
            if !direct_transport {
                for (index, event) in batch.into_iter().enumerate() {
                    match event.live_event() {
                        Ok(event) => pipeline_hub.publish(event),
                        Err(error) => warn!(%error, "acknowledged event could not be fanned out"),
                    }
                    if (index + 1) % FANOUT_YIELD == 0 {
                        tokio::task::yield_now().await;
                    }
                }
            }
        }
    });

    let measurement_store = store.clone();
    let measurement_health = health.clone();
    let mut measurement_shutdown = shutdown_rx.clone();
    tasks.spawn(async move {
        let mut measurements = time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                changed = measurement_shutdown.changed() => {
                    if changed.is_err() || *measurement_shutdown.borrow() { return Ok(()); }
                }
                _ = measurements.tick() => {
                    if let Err(error) = measurement_store.record_feed_measurement(
                        measurement_health.upstream_connected(),
                        measurement_health.last_upstream_event(),
                    ).await {
                        warn!(%error, "feed measurement persistence failed");
                    }
                }
            }
        }
    });

    let retention_days = config.retention_days;
    let mut retention_shutdown = shutdown_rx.clone();
    tasks.spawn(async move {
        let mut retention = time::interval(Duration::from_secs(24 * 60 * 60));
        let expire = async {
            loop {
                retention.tick().await;
                if let Err(error) = store.run_retention(retention_days).await {
                    warn!(%error, "retention maintenance failed");
                }
            }
        };
        tokio::select! {
            // Expiry works in small steps, so stopping between them loses nothing.
            () = stopped(&mut retention_shutdown) => Ok(()),
            () = expire => Ok(()),
        }
    });

    let mut server_shutdown = shutdown_rx.clone();
    let mut server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move { stopped(&mut server_shutdown).await })
            .await
    });
    info!(address = %config.bind_addr, "market-data service ready");

    let mut stop = pin!(shutdown_signal());
    // Requests would still be answered after a background task died, but no price would arrive
    // again. Exiting lets the supervisor start a working process.
    let failure = loop {
        tokio::select! {
            _ = &mut stop => break None,
            result = &mut server => break Some(format!("HTTP server stopped: {result:?}")),
            Some(result) = tasks.join_next() => match result {
                // Without ingestion the provider and the pipeline have nothing to do.
                Ok(Ok(())) if !config.alpaca.enabled => {}
                result => break Some(format!("background task stopped: {result:?}")),
            },
        }
    };

    health.mark_shutting_down();
    let _ = shutdown_tx.send(true);
    let drained = time::timeout(SHUTDOWN_LIMIT, async {
        while let Some(result) = tasks.join_next().await {
            if !matches!(result, Ok(Ok(()))) {
                warn!(?result, "background task did not stop cleanly");
            }
        }
        if !server.is_finished() {
            let _ = (&mut server).await;
        }
    })
    .await;
    if drained.is_err() {
        warn!("shutdown did not finish in time");
    }
    health.set_database_ready(false);
    health.set_kafka_ready(false);
    match failure {
        Some(failure) => {
            error!(failure, "market-data service failed");
            Err(failure.into())
        }
        None => Ok(()),
    }
}

async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };
    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
