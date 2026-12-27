use indus_market_data::{
    direct::{PostgresPublisher, run_journal_fanout},
    event::NormalizedEvent,
    health::ServiceHealth,
    kafka::{EventPublisher, KafkaRecord},
    metrics::Metrics,
    persistence::{EventStore, PersistOutcome, PostgresStore},
    provider::{FeedKind, parse_message},
    streaming::StreamHub,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

// Journal tests read every row after a cursor, so they must not run at the same time.
static JOURNAL: Mutex<()> = Mutex::const_new(());

#[tokio::test]
async fn duplicate_reordered_and_unsupported_events_are_explicit() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let store = PostgresStore::connect(&database_url).await.unwrap();
    let mut events = parse_message(
        include_str!("fixtures/alpaca_equity.json"),
        FeedKind::Equity,
    )
    .unwrap();
    events.reverse();
    for (offset, event) in events.iter().enumerate() {
        let record = record(event, offset as i64);
        assert_eq!(
            store.persist(&record).await.unwrap(),
            PersistOutcome::Stored
        );
    }
    let duplicate = record(&events[0], 50);
    assert_eq!(
        store.persist(&duplicate).await.unwrap(),
        PersistOutcome::Duplicate
    );

    let mut unsupported = events[1].clone();
    match &mut unsupported {
        NormalizedEvent::Bar(event) => event.envelope.as_mut().unwrap().schema_version = 999,
        NormalizedEvent::Quote(event) => event.envelope.as_mut().unwrap().schema_version = 999,
    }
    let rejected = record(&unsupported, 51);
    assert_eq!(
        store.persist(&rejected).await.unwrap(),
        PersistOutcome::Rejected
    );

    let mut invalid_id = events[0].clone();
    invalid_id.envelope_mut().event_id = "not-a-uuid".into();
    assert_eq!(
        store.persist(&record(&invalid_id, 52)).await.unwrap(),
        PersistOutcome::Rejected
    );

    let mut missing_timestamp = events[1].clone();
    missing_timestamp.envelope_mut().occurred_at = None;
    assert_eq!(
        store
            .persist(&record(&missing_timestamp, 53))
            .await
            .unwrap(),
        PersistOutcome::Rejected
    );
}

#[tokio::test]
async fn direct_events_commit_without_kafka_offsets_and_replay_from_the_journal() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let _journal = JOURNAL.lock().await;
    let store = Arc::new(PostgresStore::connect(&database_url).await.unwrap());
    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let mut events = parse_message(
        include_str!("fixtures/alpaca_crypto.json"),
        FeedKind::Crypto,
    )
    .unwrap();
    let event = events.pop().unwrap();
    let mut event = event;
    let unique = format!("{}-{:?}", std::process::id(), std::time::SystemTime::now());
    event.envelope_mut().event_id =
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, unique.as_bytes()).to_string();
    let id = uuid::Uuid::parse_str(&event.envelope().unwrap().event_id).unwrap();
    let cursor = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(sequence), 0) FROM market_data.direct_event_journal",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let metrics = Metrics::new().unwrap();
    let publisher = PostgresPublisher::new(store.clone(), metrics.clone());
    publisher
        .publish(std::slice::from_ref(&event))
        .await
        .unwrap();
    publisher
        .publish(std::slice::from_ref(&event))
        .await
        .unwrap();
    assert_eq!(metrics.persisted.get(), 1);
    assert_eq!(metrics.duplicates.get(), 1);
    assert_eq!(metrics.rejected.get(), 0);
    let position = sqlx::query_as::<_, (Option<i32>, Option<i64>)>(
        "SELECT partition_id, offset_id FROM market_data.consumed_events WHERE event_id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(position, (None, None));
    let journal = store.journal_after(cursor, 10).await.unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(
        NormalizedEvent::decode(&journal[0].1, &journal[0].2)
            .unwrap()
            .envelope()
            .unwrap()
            .event_id,
        id.to_string()
    );

    let hub = Arc::new(StreamHub::new(16, 16, Duration::from_secs(30)));
    let health = Arc::new(ServiceHealth::default());
    health.set_postgres_transport(true);
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let fanout = tokio::spawn(run_journal_fanout(
        store,
        hub.clone(),
        health.clone(),
        metrics.clone(),
        16,
        receiver,
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !hub
                .subscribe(event.symbol(), Some("missing-cursor"))
                .replay
                .is_empty()
                && health.readiness().transport == "ready"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let replay = hub.subscribe(event.symbol(), Some("missing-cursor"));
    assert!(replay.replay_gap);
    assert!(replay.replay.iter().any(|entry| entry.id == id.to_string()));
    assert!(metrics.journal_fanout_rows.get() >= 1);
    assert!(metrics.journal_cursor.get() > cursor);
    shutdown.send(true).unwrap();
    fanout.await.unwrap().unwrap();
}

#[tokio::test]
async fn direct_batches_store_every_field_once_and_keep_arrival_order() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let _journal = JOURNAL.lock().await;
    let store = Arc::new(PostgresStore::connect(&database_url).await.unwrap());
    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let cursor = journal_end(&pool).await;
    let single = unique_events("single");
    let mut batch = unique_events("batch");
    if let NormalizedEvent::Quote(quote) = &mut batch[1] {
        quote.conditions = vec!["R".into(), "a \"b\", {c}".into(), "R".into()];
    }
    // The first event was stored earlier, and the last repeats one from the same batch.
    store.persist_direct(&single[0]).await.unwrap();
    let mut events = vec![single[0].clone()];
    events.extend(batch.iter().rev().cloned());
    events.push(batch[0].clone());

    let metrics = Metrics::new().unwrap();
    let publisher = PostgresPublisher::new(store.clone(), metrics.clone());
    publisher.publish(&events).await.unwrap();
    assert_eq!(metrics.persisted.get(), 2);
    assert_eq!(metrics.duplicates.get(), 2);
    publisher.publish(&events).await.unwrap();
    assert_eq!(metrics.persisted.get(), 2);
    assert_eq!(metrics.duplicates.get(), 6);

    let journal = store.journal_after(cursor, 10).await.unwrap();
    let journaled = journal
        .iter()
        .map(|(_, topic, payload)| id(&NormalizedEvent::decode(topic, payload).unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(journaled, [id(&single[0]), id(&batch[1]), id(&batch[0])]);

    // Both write paths must produce the same rows.
    store.persist_direct(&single[1]).await.unwrap();
    assert_eq!(
        row(&pool, "bars", &batch[0]).await,
        row(&pool, "bars", &single[0]).await
    );
    let mut batched = row(&pool, "quotes", &batch[1]).await;
    assert_eq!(
        batched["conditions"],
        serde_json::json!(["R", "a \"b\", {c}", "R"])
    );
    batched["conditions"] = serde_json::json!(["R"]);
    assert_eq!(batched, row(&pool, "quotes", &single[1]).await);
}

#[tokio::test]
async fn an_invalid_event_does_not_block_valid_events_ahead_of_it() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let _journal = JOURNAL.lock().await;
    let store = Arc::new(PostgresStore::connect(&database_url).await.unwrap());
    let mut events = unique_events("invalid");
    if let NormalizedEvent::Quote(quote) = &mut events[1] {
        quote.bid_price = "2".into();
        quote.ask_price = "1".into();
    }
    events.push(unique_events("after-invalid").remove(0));

    // The batch itself is all or nothing.
    assert!(store.persist_direct_batch(&events).await.is_err());
    assert!(!store.has_consumed_event(id(&events[0])).await.unwrap());

    let metrics = Metrics::new().unwrap();
    let publisher = PostgresPublisher::new(store.clone(), metrics.clone());
    assert!(publisher.publish(&events).await.is_err());
    assert_eq!(metrics.persisted.get(), 1);
    assert!(store.has_consumed_event(id(&events[0])).await.unwrap());
    assert!(!store.has_consumed_event(id(&events[1])).await.unwrap());
    assert!(!store.has_consumed_event(id(&events[2])).await.unwrap());
}

#[tokio::test]
async fn journal_fanout_reads_a_backlog_without_waiting_between_pages() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let _journal = JOURNAL.lock().await;
    let store = Arc::new(PostgresStore::connect(&database_url).await.unwrap());
    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let metrics = Metrics::new().unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let template = unique_events("backlog").remove(1);
    let events = (0..10_000)
        .map(|index| with_id(&template, &format!("backlog-{index}")))
        .collect::<Vec<_>>();
    for batch in events.chunks(1000) {
        store.persist_direct_batch(batch).await.unwrap();
    }
    let end = journal_end(&pool).await;

    let started = std::time::Instant::now();
    let fanout = tokio::spawn(run_journal_fanout(
        store,
        Arc::new(StreamHub::new(16, 16, Duration::from_secs(30))),
        Arc::new(ServiceHealth::default()),
        metrics.clone(),
        10_000,
        receiver,
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while metrics.journal_cursor.get() < end {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // One page per 250 ms poll would need at least 2.25 s for ten pages.
    assert!(started.elapsed() < Duration::from_millis(2200));
    shutdown.send(true).unwrap();
    fanout.await.unwrap().unwrap();
}

/// One bar and one quote with IDs that no other test run uses.
fn unique_events(label: &str) -> Vec<NormalizedEvent> {
    parse_message(
        include_str!("fixtures/alpaca_equity.json"),
        FeedKind::Equity,
    )
    .unwrap()
    .iter()
    .enumerate()
    .map(|(index, event)| with_id(event, &format!("{label}-{index}")))
    .collect()
}

fn with_id(event: &NormalizedEvent, label: &str) -> NormalizedEvent {
    let unique = format!(
        "{label}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
    );
    let mut event = event.clone();
    event.envelope_mut().event_id =
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, unique.as_bytes()).to_string();
    event
}

fn id(event: &NormalizedEvent) -> uuid::Uuid {
    uuid::Uuid::parse_str(&event.envelope().unwrap().event_id).unwrap()
}

async fn journal_end(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT COALESCE(MAX(sequence), 0) FROM market_data.direct_event_journal")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The stored row without its event ID, which is the only field that differs between copies.
async fn row(pool: &sqlx::PgPool, table: &str, event: &NormalizedEvent) -> serde_json::Value {
    let query = format!(
        "SELECT (to_jsonb(item) - 'event_id')::text FROM market_data.{table} item WHERE event_id = $1"
    );
    let row = sqlx::query_scalar::<_, String>(&query)
        .bind(id(event))
        .fetch_one(pool)
        .await
        .unwrap();
    serde_json::from_str(&row).unwrap()
}

trait EnvelopeMut {
    fn envelope_mut(&mut self) -> &mut indus_market_data::event::EventEnvelope;
}

impl EnvelopeMut for NormalizedEvent {
    fn envelope_mut(&mut self) -> &mut indus_market_data::event::EventEnvelope {
        match self {
            NormalizedEvent::Bar(event) => event.envelope.as_mut().unwrap(),
            NormalizedEvent::Quote(event) => event.envelope.as_mut().unwrap(),
        }
    }
}

fn record(event: &NormalizedEvent, offset: i64) -> KafkaRecord {
    KafkaRecord {
        topic: event.topic().into(),
        payload: event.encode(),
        event_id: Some(event.envelope().unwrap().event_id.clone()),
        // Cargo executes integration-test binaries concurrently. Keep this
        // synthetic database fixture disjoint from the live Kafka test,
        // which consumes the broker-assigned partition zero.
        partition: 32_767,
        offset,
    }
}
