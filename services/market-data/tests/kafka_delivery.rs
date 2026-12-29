use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use indus_market_data::{
    config::KafkaConfig,
    event::NormalizedEvent,
    health::ServiceHealth,
    kafka::{EventPublisher, KafkaPublisher, KafkaRecord, run_consumer},
    metrics::Metrics,
    persistence::{EventStore, PersistOutcome, PostgresStore, StoreError},
    provider::{FeedKind, parse_message},
};
use tokio::{
    sync::{Mutex, watch},
    time,
};
use uuid::Uuid;

// Every consumer here reads both topics from the start, so the tests must not overlap.
static TOPICS: Mutex<()> = Mutex::const_new(());

#[tokio::test]
async fn transactional_publish_is_consumed_before_offsets_advance() {
    let (Ok(database_url), Ok(brokers)) = (
        std::env::var("TEST_DATABASE_URL"),
        std::env::var("TEST_KAFKA_BROKERS"),
    ) else {
        eprintln!(
            "skipping Kafka integration test: TEST_DATABASE_URL or TEST_KAFKA_BROKERS is unset"
        );
        return;
    };
    let _topics = TOPICS.lock().await;
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let config = KafkaConfig {
        bootstrap_servers: brokers,
        transactional_id: format!("indus-market-test-{nonce}"),
        group_id: format!("indus-market-test-{nonce}"),
        security_protocol: "PLAINTEXT".into(),
        sasl_mechanism: None,
        sasl_username: None,
        sasl_password: None,
        ssl_ca_location: None,
        aws_region: None,
    };
    let store = Arc::new(PostgresStore::connect(&database_url).await.unwrap());
    let mut events = parse_message(
        include_str!("fixtures/alpaca_equity.json"),
        FeedKind::Equity,
    )
    .unwrap();
    events.reverse();
    // Enough same-symbol quotes that records in one transaction overlap in flight.
    let quote = events[0].clone();
    events.extend(std::iter::repeat_n(quote, 48));
    for (index, event) in events.iter_mut().enumerate() {
        let id = Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!("kafka-integration-{nonce}-{index}").as_bytes(),
        );
        match event {
            NormalizedEvent::Bar(event) => {
                event.envelope.as_mut().unwrap().event_id = id.to_string()
            }
            NormalizedEvent::Quote(event) => {
                event.envelope.as_mut().unwrap().event_id = id.to_string()
            }
        }
    }
    let ids = events
        .iter()
        .map(|event| Uuid::parse_str(&event.envelope().unwrap().event_id).unwrap())
        .collect::<Vec<_>>();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let metrics = Metrics::new().unwrap();
    let consumer = tokio::spawn(run_consumer(
        config.clone(),
        store.clone(),
        metrics.clone(),
        Arc::new(ServiceHealth::default()),
        shutdown_rx,
    ));
    time::sleep(Duration::from_millis(500)).await;

    let publisher = KafkaPublisher::new(&config).unwrap();
    publisher.publish(&events).await.unwrap();
    publisher.publish(&events).await.unwrap();

    time::timeout(Duration::from_secs(15), async {
        loop {
            if futures::future::try_join_all(
                ids.iter()
                    .map(|event_id| store.has_consumed_event(*event_id)),
            )
            .await
            .unwrap()
            .into_iter()
            .all(|exists| exists)
            {
                break;
            }
            time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("Kafka records were not persisted before the deadline");

    time::timeout(Duration::from_secs(10), async {
        while metrics.duplicates.get() < events.len() as u64 {
            time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("duplicate outcomes were not counted");
    // A batch in progress has a size but no duration yet, so the consumer must have stopped.
    shutdown_tx.send(true).unwrap();
    consumer.await.unwrap().unwrap();
    assert!(metrics.persisted.get() >= events.len() as u64);
    // Records are persisted together, so the duration counts batches and the batch sizes add up.
    assert!(metrics.consume_batch_size.get_sample_sum() >= 2. * events.len() as f64);
    let batches = metrics.consume_batch_size.get_sample_count();
    assert!(metrics.consume_persist_duration_seconds.get_sample_count() >= batches);
    assert!(batches < 2 * events.len() as u64);

    // Records for one symbol share a partition, where their offsets must follow batch order.
    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let mut offsets = Vec::new();
    for (event, id) in events.iter().zip(&ids) {
        if matches!(event, NormalizedEvent::Quote(_)) {
            let offset = sqlx::query_scalar::<_, i64>(
                "SELECT offset_id FROM market_data.consumed_events WHERE event_id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            offsets.push(offset);
        }
    }
    assert_eq!(offsets.len(), 49);
    assert!(offsets.is_sorted_by(|first, second| first < second));
}

/// Stops the consumer after its first new batch is durable but before the offsets are committed.
struct CrashAfterCommit {
    store: Arc<PostgresStore>,
    armed: AtomicBool,
}

#[async_trait]
impl EventStore for CrashAfterCommit {
    async fn persist(&self, record: &KafkaRecord) -> Result<PersistOutcome, StoreError> {
        self.store.persist(record).await
    }

    async fn persist_batch(
        &self,
        records: &[KafkaRecord],
    ) -> Result<Vec<PersistOutcome>, StoreError> {
        let outcomes = self.store.persist_batch(records).await?;
        if outcomes.contains(&PersistOutcome::Stored) && self.armed.swap(false, Ordering::SeqCst) {
            panic!("simulated crash before the offset commit");
        }
        Ok(outcomes)
    }
}

#[tokio::test]
async fn a_crash_before_the_offset_commit_replays_without_loss_or_copies() {
    let (Ok(database_url), Ok(brokers)) = (
        std::env::var("TEST_DATABASE_URL"),
        std::env::var("TEST_KAFKA_BROKERS"),
    ) else {
        eprintln!(
            "skipping Kafka integration test: TEST_DATABASE_URL or TEST_KAFKA_BROKERS is unset"
        );
        return;
    };
    let _topics = TOPICS.lock().await;
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let config = KafkaConfig {
        bootstrap_servers: brokers,
        transactional_id: format!("indus-market-crash-{nonce}"),
        group_id: format!("indus-market-crash-{nonce}"),
        security_protocol: "PLAINTEXT".into(),
        sasl_mechanism: None,
        sasl_username: None,
        sasl_password: None,
        ssl_ca_location: None,
        aws_region: None,
    };
    let store = Arc::new(PostgresStore::connect(&database_url).await.unwrap());
    let quote = parse_message(
        include_str!("fixtures/alpaca_equity.json"),
        FeedKind::Equity,
    )
    .unwrap()
    .into_iter()
    .find(|event| matches!(event, NormalizedEvent::Quote(_)))
    .unwrap();
    let ids = (0..200)
        .map(|index| {
            Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("kafka-crash-{nonce}-{index}").as_bytes(),
            )
        })
        .collect::<Vec<_>>();
    let events = ids
        .iter()
        .map(|id| {
            let mut event = quote.clone();
            if let NormalizedEvent::Quote(quote) = &mut event {
                quote.envelope.as_mut().unwrap().event_id = id.to_string();
            }
            event
        })
        .collect::<Vec<_>>();
    let publisher = KafkaPublisher::new(&config).unwrap();
    for batch in events.chunks(50) {
        publisher.publish(batch).await.unwrap();
    }

    let (_shutdown, receiver) = watch::channel(false);
    let crashed = time::timeout(
        Duration::from_secs(30),
        tokio::spawn(run_consumer(
            config.clone(),
            Arc::new(CrashAfterCommit {
                store: store.clone(),
                armed: AtomicBool::new(true),
            }),
            Metrics::new().unwrap(),
            Arc::new(ServiceHealth::default()),
            receiver,
        )),
    )
    .await
    .expect("the consumer did not reach the simulated crash");
    assert!(crashed.unwrap_err().is_panic());

    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let count = async |table: &str| {
        sqlx::query_scalar::<_, i64>(&format!(
            "SELECT count(*) FROM market_data.{table} WHERE event_id = ANY($1)"
        ))
        .bind(&ids)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let stored_before_restart = count("quotes").await;
    assert!(stored_before_restart > 0);

    let metrics = Metrics::new().unwrap();
    let (shutdown, receiver) = watch::channel(false);
    let consumer = tokio::spawn(run_consumer(
        config,
        store,
        metrics.clone(),
        Arc::new(ServiceHealth::default()),
        receiver,
    ));
    time::timeout(Duration::from_secs(30), async {
        while metrics.duplicates.get() < stored_before_restart as u64
            || count("quotes").await < ids.len() as i64
        {
            time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the restarted consumer did not replay the uncommitted records");
    assert_eq!(count("quotes").await, ids.len() as i64);
    assert_eq!(count("consumed_events").await, ids.len() as i64);
    shutdown.send(true).unwrap();
    consumer.await.unwrap().unwrap();
}
