use axum::{
    Json, Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    routing::{get, post},
};
use futures::{SinkExt, StreamExt};
use mdload::{Generator, Ledger, Plan, Result, append, now_ns, save};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio::{
    sync::mpsc,
    time::{self, Duration, Instant},
};

struct Frame {
    events: Vec<Value>,
    due: Instant,
}
struct Feed {
    symbols: HashSet<String>,
    sender: mpsc::Sender<Frame>,
    queued: Arc<AtomicU64>,
}
struct Shared {
    feeds: Mutex<Vec<Feed>>,
    stop: AtomicBool,
    running: AtomicBool,
    out: PathBuf,
    ledger: Mutex<Option<Ledger>>,
    plan: Mutex<Option<Plan>>,
    sent: AtomicU64,
    unsent: AtomicU64,
    scheduled: AtomicU64,
    connection: AtomicU64,
}
type S = Arc<Shared>;
pub async fn run(out: PathBuf) -> Result<()> {
    std::fs::create_dir_all(&out)?;
    let state = Arc::new(Shared {
        feeds: Mutex::new(Vec::new()),
        stop: AtomicBool::new(false),
        running: AtomicBool::new(false),
        out,
        ledger: Mutex::new(None),
        plan: Mutex::new(None),
        sent: AtomicU64::new(0),
        unsent: AtomicU64::new(0),
        scheduled: AtomicU64::new(0),
        connection: AtomicU64::new(0),
    });
    let app = Router::new()
        .route("/stocks", get(upgrade))
        .route("/crypto", get(upgrade))
        .route("/stage", post(stage))
        .route("/status", get(status))
        .route("/stop", post(stop))
        .route("/disconnect", post(disconnect))
        .with_state(state);
    axum::serve(tokio::net::TcpListener::bind("0.0.0.0:8090").await?, app).await?;
    Ok(())
}
async fn upgrade(State(s): State<S>, ws: WebSocketUpgrade) -> axum::response::Response {
    ws.on_upgrade(move |socket| connection(s, socket))
}
async fn status(State(s): State<S>) -> Json<Value> {
    let feeds = s.feeds.lock().unwrap();
    Json(
        json!({"at_ns":now_ns(),"running":s.running.load(Ordering::Relaxed),"scheduled":s.scheduled.load(Ordering::Relaxed),"sent":s.sent.load(Ordering::Relaxed),"unsent":s.unsent.load(Ordering::Relaxed),"feeds":feeds.len(),"outbox":feeds.iter().map(|f|f.queued.load(Ordering::Relaxed)).sum::<u64>()}),
    )
}
async fn stop(State(s): State<S>) -> Json<Value> {
    s.stop.store(true, Ordering::Relaxed);
    status(State(s)).await
}
async fn disconnect(State(s): State<S>) -> StatusCode {
    s.feeds.lock().unwrap().clear();
    StatusCode::OK
}
async fn stage(State(s): State<S>, Json(mut plan): Json<Plan>) -> (StatusCode, Json<Value>) {
    if let Err(e) = plan.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        );
    }
    if s.running.swap(true, Ordering::SeqCst) {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error":"one stage per source process"})),
        );
    }
    plan.epoch_ns = now_ns();
    *s.plan.lock().unwrap() = Some(plan.clone());
    let result = (|| -> Result<()> {
        save(&s.out.join("plan.json"), &plan)?;
        *s.ledger.lock().unwrap() = Some(Ledger::create(
            &s.out.join("send-times.bin"),
            plan.rate * plan.seconds,
        )?);
        Ok(())
    })();
    if let Err(e) = result {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        );
    }
    tokio::spawn(async move {
        if let Err(e) = schedule(s.clone(), plan).await {
            eprintln!("source failed: {e}");
            s.stop.store(true, Ordering::Relaxed);
        }
        s.running.store(false, Ordering::Relaxed);
    });
    (StatusCode::ACCEPTED, Json(json!({"started":true})))
}
async fn connection(s: S, mut socket: WebSocket) {
    // Never record auth payloads, even though this stack uses disposable values.
    let mut symbols = HashSet::new();
    while let Some(Ok(Message::Text(text))) = socket.recv().await {
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        if v["action"] == "auth" {
            if socket
                .send(Message::Text(
                    r#"[{"T":"success","msg":"authenticated"}]"#.into(),
                ))
                .await
                .is_err()
            {
                return;
            }
        } else if v["action"] == "subscribe" {
            for key in ["quotes", "bars"] {
                if let Some(items) = v[key].as_array() {
                    for symbol in items {
                        if let Some(symbol) = symbol.as_str() {
                            symbols.insert(symbol.to_owned());
                        }
                    }
                }
            }
            if socket
                .send(Message::Text(
                    json!([{"T":"subscription","quotes":v["quotes"],"bars":v["bars"]}])
                        .to_string()
                        .into(),
                ))
                .await
                .is_err()
            {
                return;
            }
            break;
        }
    }
    if symbols.is_empty() {
        return;
    }
    let (tx, mut rx) = mpsc::channel::<Frame>(100_000);
    let queued = Arc::new(AtomicU64::new(0));
    s.feeds.lock().unwrap().push(Feed {
        symbols,
        sender: tx,
        queued: queued.clone(),
    });
    let id = s.connection.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut incoming) = socket.split();
    loop {
        tokio::select! {
            frame=rx.recv() => {
                let Some(frame)=frame else { break; };
                let count=frame.events.len() as u64;
                let at=now_ns();
                let lateness_ms=frame.due.elapsed().as_secs_f64()*1000.;
                let mut wire_events = frame.events.clone();
                let plan = s.plan.lock().unwrap().clone();
                if let Some(plan) = &plan {
                    for event in &mut wire_events {
                        if event["i"].as_u64() == Some(plan.rate * 10 + 1) {
                            if plan.fault == "F8" { event["T"] = json!("q"); event["bp"] = json!({"invalid":true}); }
                            if plan.fault == "F9" { event["T"] = json!("q"); event["bp"] = json!(200); event["ap"] = json!(100); event["bs"] = json!(10); event["as"] = json!(10); }
                        }
                    }
                }
                let text=serde_json::to_string(&wire_events).unwrap();
                let payload_bytes=text.len();
                if sink.send(Message::Text(text.into())).await.is_err() { queued.fetch_sub(count,Ordering::Relaxed); s.unsent.fetch_add(count,Ordering::Relaxed); break; }
                let sequences:Vec<u64>=frame.events.iter().map(|v|v["i"].as_u64().unwrap()).collect();
                let result=(|| -> Result<()> {
                    let mut guard=s.ledger.lock().unwrap();
                    let ledger=guard.as_mut().ok_or("source ledger absent")?;
                    for seq in &sequences { ledger.sent(*seq,at)?; }
                    // Each frame is a sent range ledger; non-contiguous symbol routing is explicit.
                    append(&s.out.join("frames.jsonl"),&json!({"connection":id,"sequences":sequences,"at_ns":at,"lateness_ms":lateness_ms,"count":count,"payload_bytes":payload_bytes}))?; Ok(())
                })();
                if let Err(e)=result { eprintln!("ledger write failed: {e}"); s.stop.store(true,Ordering::Relaxed); break; }
                s.sent.fetch_add(count,Ordering::Relaxed); queued.fetch_sub(count,Ordering::Relaxed);
                if plan.as_ref().is_some_and(|p|p.fault == "F7") && sequences[0].is_multiple_of(20) {
                    if sink.send(Message::Text(serde_json::to_string(&frame.events).unwrap().into())).await.is_err() { break; }
                    if append(&s.out.join("duplicates.jsonl"), &json!({"at_ns":now_ns(),"sequences":sequences,"count":count})).is_err() { s.stop.store(true,Ordering::Relaxed); break; }
                }
            },
            message=incoming.next() => { match message { Some(Ok(Message::Ping(p))) => { if sink.send(Message::Pong(p)).await.is_err() { break; } }, Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break, _=>{} } }
        }
    }
    s.unsent
        .fetch_add(queued.swap(0, Ordering::Relaxed), Ordering::Relaxed);
    s.feeds.lock().unwrap().retain(|f| !f.sender.is_closed());
}
async fn schedule(s: S, plan: Plan) -> Result<()> {
    let mut generator = Generator::new(plan.clone());
    let start = Instant::now();
    let mut tick = time::interval(Duration::from_millis(1));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut seq = 0;
    let mut last_sample = Instant::now();
    while seq < plan.rate * plan.seconds && !s.stop.load(Ordering::Relaxed) {
        tick.tick().await;
        let due = (start.elapsed().as_secs_f64() * plan.rate as f64).floor() as u64;
        let due = due.min(plan.rate * plan.seconds);
        {
            let mut feeds = s.feeds.lock().unwrap();
            feeds.retain(|f| !f.sender.is_closed());
            let mut pending: Vec<Vec<Value>> = (0..feeds.len()).map(|_| Vec::new()).collect();
            while seq < due {
                seq += 1;
                let event = generator.event(seq);
                if let Some(index) = feeds
                    .iter()
                    .position(|f| f.symbols.contains(event["S"].as_str().unwrap()))
                {
                    pending[index].push(event);
                } else {
                    s.unsent.fetch_add(1, Ordering::Relaxed);
                }
            }
            let mut total_queued = feeds
                .iter()
                .map(|f| f.queued.load(Ordering::Relaxed))
                .sum::<u64>();
            for (feed, events) in feeds.iter().zip(pending) {
                for chunk in events.chunks(plan.frame_max) {
                    let count = chunk.len() as u64;
                    if total_queued + count > plan.rate {
                        s.unsent.fetch_add(count, Ordering::Relaxed);
                        continue;
                    }
                    let first = chunk[0]["i"].as_u64().unwrap();
                    let frame = Frame {
                        events: chunk.to_vec(),
                        due: start + Duration::from_secs_f64(first as f64 / plan.rate as f64),
                    };
                    total_queued += count;
                    feed.queued.fetch_add(count, Ordering::Relaxed);
                    if feed.sender.try_send(frame).is_err() {
                        feed.queued.fetch_sub(count, Ordering::Relaxed);
                        s.unsent.fetch_add(count, Ordering::Relaxed);
                    }
                }
            }
        }
        s.scheduled.store(seq, Ordering::Relaxed);
        if last_sample.elapsed() >= Duration::from_secs(1) {
            let mut v = status(State(s.clone())).await.0;
            v["outbox"] = json!(
                s.feeds
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|f| f.queued.load(Ordering::Relaxed))
                    .sum::<u64>()
            );
            v["proc_stat"] = json!(std::fs::read_to_string("/proc/self/stat").unwrap_or_default());
            v["proc_status"] =
                json!(std::fs::read_to_string("/proc/self/status").unwrap_or_default());
            append(&s.out.join("source.jsonl"), &v)?;
            last_sample = Instant::now();
        }
    }
    // Sent writers remain alive during the orchestrator's bounded drain window.
    save(
        &s.out.join("source-stop.json"),
        &status(State(s.clone())).await.0,
    )?;
    Ok(())
}
