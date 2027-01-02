use indus_market_data::{
    direct::{PostgresPublisher, run_journal_fanout},
    event::{MarketQuoteEvent, NormalizedEvent},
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
        quote.conditions = ["R", "a \"b\", {c}", "back\\slash", "", "NULL", "R"]
            .map(String::from)
            .to_vec();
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
        serde_json::json!(["R", "a \"b\", {c}", "back\\slash", "", "NULL", "R"])
    );
    batched["conditions"] = serde_json::json!(["R"]);
    assert_eq!(batched, row(&pool, "quotes", &single[1]).await);
}

/// A quote changed so that the database can never hold it.
fn refused_quote(label: &str, change: fn(&mut MarketQuoteEvent)) -> NormalizedEvent {
    let mut event = unique_events(label).remove(1);
    if let NormalizedEvent::Quote(quote) = &mut event {
        change(quote);
    }
    event
}

#[tokio::test]
async fn refused_events_are_set_aside_without_blocking_later_ones() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let _journal = JOURNAL.lock().await;
    let store = Arc::new(PostgresStore::connect(&database_url).await.unwrap());
    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let good = |label: &str| unique_events(label).remove(0);
    // A bid without an ask arrives with an ask price of zero.
    let one_sided = refused_quote("one-sided", |quote| quote.ask_price = "0".into());
    let negative = refused_quote("negative", |quote| quote.bid_size = "-1".into());
    let too_large = refused_quote("too-large", |quote| {
        quote.ask_price = format!("1{}", "0".repeat(30))
    });

    // An invalid event found beforehand leaves the rest of its batch in one transaction.
    use PersistOutcome::{Rejected, Stored};
    let recognized = [good("before"), one_sided.clone(), good("after")];
    assert_eq!(
        store.persist_direct_batch(&recognized).await.unwrap(),
        [Stored, Rejected, Stored]
    );

    // An event that only the database refuses fails the batch, which is then stored one by one.
    let refused = [
        good("before"),
        negative.clone(),
        too_large.clone(),
        good("after"),
    ];
    assert!(store.persist_direct_batch(&refused).await.is_err());
    assert!(!store.has_consumed_event(id(&refused[0])).await.unwrap());
    let metrics = Metrics::new().unwrap();
    let publisher = PostgresPublisher::new(store.clone(), metrics.clone());
    publisher.publish(&refused).await.unwrap();
    assert_eq!(metrics.persisted.get(), 2);
    assert_eq!(metrics.rejected.get(), 2);
    for event in [&recognized[0], &recognized[2], &refused[0], &refused[3]] {
        assert!(store.has_consumed_event(id(event)).await.unwrap());
    }

    // The provider repeats events after a reconnect. Each refusal is still recorded once.
    publisher.publish(&refused).await.unwrap();
    assert_eq!(metrics.persisted.get(), 2);
    assert_eq!(metrics.duplicates.get(), 2);
    for (event, reason) in [
        (&one_sided, "ask price is below the bid price"),
        (&negative, "violates check constraint"),
        (&too_large, "numeric field overflow"),
    ] {
        assert!(!store.has_consumed_event(id(event)).await.unwrap());
        let rows = sqlx::query_as::<_, (Option<i32>, Option<i64>, String, Vec<u8>)>(
            "SELECT partition_id, offset_id, reason, payload \
             FROM market_data.rejected_events WHERE event_id = $1",
        )
        .bind(id(event).to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        let (partition, offset, recorded, payload) = &rows[0];
        assert_eq!((partition, offset), (&None, &None));
        assert!(recorded.contains(reason), "{recorded}");
        assert_eq!(payload, &event.encode());
    }
}

#[tokio::test]
async fn kafka_batches_match_single_records_and_isolate_malformed_ones() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let store = PostgresStore::connect(&database_url).await.unwrap();
    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let base = unused_offsets();
    let single = unique_events("kafka-single");
    let batch = unique_events("kafka-batch");
    for (index, event) in single.iter().enumerate() {
        let outcome = store.persist(&record(event, base + index as i64)).await;
        assert_eq!(outcome.unwrap(), PersistOutcome::Stored);
    }
    let mut bad_version = with_id(&batch[0], "bad-version");
    bad_version.envelope_mut().schema_version = 999;
    let mut bad_id = batch[0].clone();
    bad_id.envelope_mut().event_id = "not-a-uuid".into();
    let mut undecodable = record(&batch[0], base + 13);
    undecodable.payload = vec![0xff; 8];

    let records = [
        record(&batch[0], base + 10),
        record(&bad_version, base + 11),
        record(&bad_id, base + 12),
        undecodable,
        record(&batch[1], base + 14),
        record(&batch[0], base + 15),
        record(&single[0], base + 16),
    ];
    use PersistOutcome::{Duplicate, Rejected, Stored};
    assert_eq!(
        store.persist_batch(&records).await.unwrap(),
        [
            Stored, Rejected, Rejected, Rejected, Stored, Duplicate, Duplicate
        ]
    );
    for (table, index) in [("bars", 0), ("quotes", 1)] {
        assert_eq!(
            row(&pool, table, &batch[index]).await,
            row(&pool, table, &single[index]).await
        );
    }
    let position = sqlx::query_as::<_, (i32, i64)>(
        "SELECT partition_id, offset_id FROM market_data.consumed_events WHERE event_id = $1",
    )
    .bind(id(&batch[0]))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(position, (records[0].partition, base + 10));

    // A crash after the database commit delivers the same records again.
    assert_eq!(
        store.persist_batch(&records).await.unwrap(),
        [
            Duplicate, Rejected, Rejected, Rejected, Duplicate, Duplicate, Duplicate
        ]
    );
    let rejected = sqlx::query_as::<_, (i64, Vec<u8>)>(
        "SELECT offset_id, payload FROM market_data.rejected_events \
         WHERE partition_id = $1 AND offset_id BETWEEN $2 AND $3 ORDER BY offset_id",
    )
    .bind(records[0].partition)
    .bind(base)
    .bind(base + 20)
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected = records[1..4]
        .iter()
        .map(|record| (record.offset, record.payload.clone()))
        .collect::<Vec<_>>();
    assert_eq!(rejected, expected);
}

#[tokio::test]
async fn repeats_within_a_batch_keep_the_offset_of_the_first_copy() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let store = PostgresStore::connect(&database_url).await.unwrap();
    let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
    let base = unused_offsets();
    let quote = unique_events("kafka-repeat").remove(1);
    // Enough events with the same time that an order without a tie-break mixes the copies up.
    let events = (0..50)
        .map(|index| with_id(&quote, &format!("repeat-{index}")))
        .collect::<Vec<_>>();
    let records = events
        .iter()
        .chain(&events)
        .zip(base..)
        .map(|(event, offset)| KafkaRecord {
            // Its own partition, so this range cannot overlap another test's offsets.
            partition: 32_766,
            ..record(event, offset)
        })
        .collect::<Vec<_>>();

    let outcomes = store.persist_batch(&records).await.unwrap();
    assert_eq!(outcomes[..50], [PersistOutcome::Stored; 50]);
    assert_eq!(outcomes[50..], [PersistOutcome::Duplicate; 50]);
    for (event, expected) in events.iter().zip(base..) {
        let offset = sqlx::query_scalar::<_, i64>(
            "SELECT offset_id FROM market_data.consumed_events WHERE event_id = $1",
        )
        .bind(id(event))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(offset, expected);
    }
}

#[tokio::test]
async fn a_refused_kafka_batch_stores_nothing_and_is_not_mistaken_for_an_outage() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let store = PostgresStore::connect(&database_url).await.unwrap();
    let base = unused_offsets();
    let events = unique_events("kafka-refused");
    let used = unique_events("kafka-used-position").remove(0);
    store.persist(&record(&used, base)).await.unwrap();

    // A different event at a recorded position must stay an error, not become a silent skip.
    let reused = store
        .persist_batch(&[record(&events[0], base)])
        .await
        .unwrap_err();
    assert!(!reused.is_unreachable());
    assert!(store.persist(&record(&events[0], base)).await.is_err());

    let negative = refused_quote("kafka-negative", |quote| quote.bid_size = "-1".into());
    let records = [record(&events[0], base + 1), record(&negative, base + 2)];
    let refused = store.persist_batch(&records).await.unwrap_err();
    assert!(!refused.is_unreachable());
    assert!(!store.has_consumed_event(id(&events[0])).await.unwrap());

    // The consumer then stores the records one at a time, which sets the invalid one aside.
    use PersistOutcome::{Rejected, Stored};
    assert_eq!(store.persist(&records[0]).await.unwrap(), Stored);
    assert_eq!(store.persist(&records[1]).await.unwrap(), Rejected);

    let one_sided = refused_quote("kafka-one-sided", |quote| quote.ask_price = "0".into());
    let records = [record(&one_sided, base + 3), record(&events[1], base + 4)];
    assert_eq!(
        store.persist_batch(&records).await.unwrap(),
        [Rejected, Stored]
    );
}

#[tokio::test]
async fn a_populated_database_upgrades_and_still_recognizes_earlier_events() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    let admin = sqlx::PgPool::connect(&database_url).await.unwrap();
    let name = format!("market_upgrade_{}", unused_offsets());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let mut url = url::Url::parse(&database_url).unwrap();
    url.set_path(&name);

    let pool = sqlx::PgPool::connect(url.as_str()).await.unwrap();
    let mut migrator = sqlx::migrate!();
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|migration| migration.version <= 2)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    migrator.run(&pool).await.unwrap();
    // Alpaca timestamps carry nanoseconds, which PostgreSQL stores as microseconds.
    let mut event = unique_events("upgrade").remove(1);
    event.envelope_mut().occurred_at.as_mut().unwrap().nanos = 123_456_789;
    let envelope = event.envelope().unwrap();
    let occurred_at =
        indus_market_data::event::timestamp(envelope.occurred_at.as_ref(), "occurred_at").unwrap();
    sqlx::query(
        "INSERT INTO market_data.consumed_events (event_id, topic, occurred_at) VALUES ($1, $2, $3)",
    )
    .bind(id(&event))
    .bind(event.topic())
    .bind(occurred_at)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO market_data.direct_event_journal (event_id, topic, payload) VALUES ($1, $2, $3)",
    )
    .bind(id(&event))
    .bind(event.topic())
    .bind(event.encode())
    .execute(&pool)
    .await
    .unwrap();

    let store = PostgresStore::connect(url.as_str()).await.unwrap();
    assert_eq!(
        store
            .persist_direct_batch(std::slice::from_ref(&event))
            .await
            .unwrap(),
        [PersistOutcome::Duplicate]
    );
    assert_eq!(
        store.persist_direct(&event).await.unwrap(),
        PersistOutcome::Duplicate
    );

    let fresh = with_id(&event, "upgrade-fresh");
    assert_eq!(
        store
            .persist_direct_batch(&[fresh.clone(), fresh.clone()])
            .await
            .unwrap(),
        [PersistOutcome::Stored, PersistOutcome::Duplicate]
    );
    // A journal row must keep pointing at a recorded event, and follows it when it expires.
    let orphan = sqlx::query(
        "INSERT INTO market_data.direct_event_journal (event_id, topic, payload) VALUES ($1, $2, '')",
    )
    .bind(id(&event))
    .bind(event.topic())
    .execute(&pool)
    .await;
    assert!(orphan.is_err());
    sqlx::query("DELETE FROM market_data.consumed_events WHERE event_id = $1")
        .bind(id(&fresh))
        .execute(&pool)
        .await
        .unwrap();
    let journaled = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM market_data.direct_event_journal WHERE event_id = $1",
    )
    .bind(id(&fresh))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(journaled, 0);
    store.run_retention(30).await.unwrap();

    drop(store);
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
}

#[tokio::test]
async fn retention_removes_only_expired_rows_and_works_through_a_backlog() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    // Expiry covers whole tables, so it runs on a database that no other test uses.
    let admin = sqlx::PgPool::connect(&database_url).await.unwrap();
    let name = format!("retention_{}", std::process::id());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let mut url = url::Url::parse(&database_url).unwrap();
    url.set_path(&name);
    let store = PostgresStore::connect(url.as_str()).await.unwrap();
    let pool = sqlx::PgPool::connect(url.as_str()).await.unwrap();
    assert_eq!(store.last_stored_at().await.unwrap(), None);

    // More expired rows than one statement removes, and one recent row in every table.
    sqlx::raw_sql(
        "CREATE TABLE market_data.quotes_2020_01 PARTITION OF market_data.quotes
           FOR VALUES FROM ('2020-01-01') TO ('2020-02-01');
         INSERT INTO market_data.quotes (event_id, symbol, asset_class, observed_at, bid_price,
             ask_price, bid_size, ask_size, provider_sequence, occurred_at)
           SELECT gen_random_uuid(), 'AAPL', 'equity', ts, 1, 2, 1, 1, 0, ts
           FROM unnest(ARRAY['2020-01-15', '2019-01-15', now()::text]::timestamptz[]) AS ts;
         INSERT INTO market_data.consumed_events (event_id, topic, occurred_at, consumed_at)
           SELECT gen_random_uuid(), 'market.quotes.v1', ts, ts
           FROM generate_series(1, 12000) AS n,
             LATERAL (SELECT now() - interval '200 days' + n * interval '1 second' AS ts) AS times;
         INSERT INTO market_data.consumed_events (event_id, topic, occurred_at)
           VALUES (gen_random_uuid(), 'market.quotes.v1', now());
         INSERT INTO market_data.direct_event_journal (event_id, occurred_at, topic, payload, recorded_at)
           SELECT event_id, occurred_at, topic, '', consumed_at FROM market_data.consumed_events;
         WITH quote AS (
           INSERT INTO market_data.quotes (event_id, symbol, asset_class, observed_at, bid_price,
               ask_price, bid_size, ask_size, provider_sequence, occurred_at)
             VALUES (gen_random_uuid(), 'MSFT', 'equity', now() - interval '4 days', 1, 2, 1, 1, 0,
               now() - interval '4 days')
             RETURNING event_id, occurred_at),
         identity AS (
           INSERT INTO market_data.consumed_events (event_id, topic, occurred_at, consumed_at)
             SELECT event_id, 'market.quotes.v1', occurred_at, occurred_at FROM quote)
         INSERT INTO market_data.direct_event_journal (event_id, occurred_at, topic, payload, recorded_at)
           SELECT event_id, occurred_at, 'market.quotes.v1', '', occurred_at FROM quote;
         INSERT INTO market_data.rejected_events (event_id, topic, reason, payload, rejected_at)
           VALUES ('old', 'market.quotes.v1', 'test', '', now() - interval '200 days'),
                  ('new', 'market.quotes.v1', 'test', '', now());",
    )
    .execute(&pool)
    .await
    .unwrap();

    store.run_retention(90).await.unwrap();

    // The quote from four days ago stays, and only its copy in the journal is gone.
    for (table, expected) in [
        ("quotes", 2),
        ("consumed_events", 2),
        ("direct_event_journal", 1),
        ("rejected_events", 1),
    ] {
        let left =
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM market_data.{table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(left, expected, "{table}");
    }
    let expired_partition =
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('market_data.quotes_2020_01') IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(expired_partition);
    assert!(store.last_stored_at().await.unwrap().is_some());
    store.run_retention(90).await.unwrap();

    // A bar whose identity has expired is not stored twice, and does not fail its batch.
    let bar = unique_events("replayed").remove(0);
    for batch in [false, true, false] {
        sqlx::raw_sql(
            "DELETE FROM market_data.direct_event_journal; DELETE FROM market_data.consumed_events",
        )
        .execute(&pool)
        .await
        .unwrap();
        if batch {
            store
                .persist_direct_batch(std::slice::from_ref(&bar))
                .await
                .unwrap();
        } else {
            store.persist_direct(&bar).await.unwrap();
        }
        let bars = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM market_data.bars")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(bars, 1);
    }

    // A step that cannot run does not keep the journal from being expired.
    sqlx::raw_sql(
        "UPDATE market_data.direct_event_journal SET recorded_at = now() - interval '4 days';
         ALTER TABLE market_data.bars RENAME TO hidden",
    )
    .execute(&pool)
    .await
    .unwrap();
    store.run_retention(90).await.unwrap_err();
    assert_eq!(journal_end(&pool).await, 0);

    drop(store);
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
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

#[tokio::test]
async fn a_journal_failure_does_not_repeat_or_skip_live_prices() {
    let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("skipping PostgreSQL integration test: TEST_DATABASE_URL is unset");
        return;
    };
    // The journal is made unavailable, so this runs on a database that no other test uses.
    let admin = sqlx::PgPool::connect(&database_url).await.unwrap();
    let name = format!("journal_failure_{}", std::process::id());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let mut url = url::Url::parse(&database_url).unwrap();
    url.set_path(&name);
    let store = Arc::new(PostgresStore::connect(url.as_str()).await.unwrap());
    let pool = sqlx::PgPool::connect(url.as_str()).await.unwrap();
    let hub = Arc::new(StreamHub::new(64, 64, Duration::from_secs(30)));
    let health = Arc::new(ServiceHealth::default());
    let (shutdown, receiver) = tokio::sync::watch::channel(false);

    let template = unique_events("failure").remove(1);
    let event = |label: &str| with_id(&template, label);
    let mut prices = hub.subscribe(template.symbol(), None).receiver;
    let fanout = tokio::spawn(run_journal_fanout(
        store.clone(),
        hub.clone(),
        health.clone(),
        Metrics::new().unwrap(),
        16,
        receiver,
    ));
    let before = event("before");
    store.persist_direct(&before).await.unwrap();
    let received = tokio::time::timeout(Duration::from_secs(5), prices.recv()).await;
    assert_eq!(received.unwrap().unwrap().id, id(&before).to_string());

    sqlx::query("ALTER TABLE market_data.direct_event_journal RENAME TO hidden")
        .execute(&pool)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while health.readiness().transport == "ready" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    sqlx::query("ALTER TABLE market_data.hidden RENAME TO direct_event_journal")
        .execute(&pool)
        .await
        .unwrap();
    let after = event("after");
    store.persist_direct(&after).await.unwrap();
    let received = tokio::time::timeout(Duration::from_secs(5), prices.recv()).await;
    assert_eq!(received.unwrap().unwrap().id, id(&after).to_string());

    shutdown.send(true).unwrap();
    fanout.await.unwrap().unwrap();
    drop(store);
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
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

/// Kafka offsets that no other test and no earlier run on this database has used.
fn unused_offsets() -> i64 {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    elapsed.as_nanos() as i64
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
