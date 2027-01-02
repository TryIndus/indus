use std::{borrow::Cow, collections::HashSet, future::Future, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use thiserror::Error;
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    event::{AssetClass, EventError, MarketBarEvent, MarketQuoteEvent, NormalizedEvent, timestamp},
    kafka::KafkaRecord,
};

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistOutcome {
    Stored,
    Duplicate,
    Rejected,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database operation failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("database migration failed: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error("event is invalid: {0}")]
    Event(#[from] EventError),
    #[error("event ID is invalid")]
    EventId,
    #[error("database did not answer in time")]
    Timeout,
}

impl StoreError {
    /// True when the database did not answer, so the same work can succeed later unchanged.
    pub fn is_unreachable(&self) -> bool {
        match self {
            Self::Database(error) => error.as_database_error().is_none(),
            Self::Timeout => true,
            _ => false,
        }
    }
}

const JOURNAL_LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtext('market_data.direct_event_journal'))";

/// A connection can die without being closed, and a query on it then waits forever. This is longer
/// than any statement is allowed to run in production.
const ANSWER_LIMIT: Duration = Duration::from_secs(45);

async fn answered<T>(work: impl Future<Output = Result<T, StoreError>>) -> Result<T, StoreError> {
    tokio::time::timeout(ANSWER_LIMIT, work)
        .await
        .unwrap_or(Err(StoreError::Timeout))
}

/// Raw quotes are kept no longer than this.
const RAW_QUOTE_DAYS: u32 = 30;
/// The journal repeats every stored event, and only live streams read it, from its newest rows. It
/// is the largest table, so it keeps just enough to look into a recent problem.
const JOURNAL_DAYS: u32 = 3;
/// Rows removed by one statement. A whole day of events in one statement outlasts the database's
/// statement timeout, so it would fail every day while the tables keep growing.
const EXPIRY_BATCH: u64 = 5_000;
const EXPIRY_PAUSE: Duration = Duration::from_millis(50);

/// The longest reason `market_data.rejected_events` accepts.
const MAX_REASON: usize = 500;

#[async_trait]
pub trait EventStore: Send + Sync {
    async fn persist(&self, record: &KafkaRecord) -> Result<PersistOutcome, StoreError>;

    /// Persists records together, returning one outcome per record in input order. After an error
    /// some records may be stored; persisting them again is safe.
    async fn persist_batch(
        &self,
        records: &[KafkaRecord],
    ) -> Result<Vec<PersistOutcome>, StoreError>;
}

/// A decoded event whose identity and timestamps were checked before a transaction is opened.
struct Prepared {
    event: NormalizedEvent,
    event_id: Uuid,
    occurred_at: DateTime<Utc>,
    position: Option<(i32, i64)>,
}

impl Prepared {
    fn new(event: NormalizedEvent, position: Option<(i32, i64)>) -> Result<Self, StoreError> {
        let envelope = event.envelope()?;
        let event_id = Uuid::parse_str(&envelope.event_id).map_err(|_| StoreError::EventId)?;
        let occurred_at = timestamp(envelope.occurred_at.as_ref(), "occurred_at")?;
        // The value PostgreSQL returns, in whole microseconds and without leap seconds, because the
        // two are compared to tell new events from duplicates.
        let occurred_at = DateTime::from_timestamp_micros(occurred_at.timestamp_micros())
            .ok_or(EventError::InvalidTimestamp("occurred_at"))?;
        match &event {
            NormalizedEvent::Bar(event) => {
                timestamp(event.window_start.as_ref(), "window_start")?;
                timestamp(event.window_end.as_ref(), "window_end")?;
            }
            NormalizedEvent::Quote(event) => {
                timestamp(event.observed_at.as_ref(), "observed_at")?;
                if is_below(&event.ask_price, &event.bid_price) {
                    return Err(EventError::CrossedQuote.into());
                }
            }
        }
        Ok(Self {
            event,
            event_id,
            occurred_at,
            position,
        })
    }
}

/// An encoded event and its Kafka position, which events written directly do not have.
struct Source<'a> {
    event_id: Option<&'a str>,
    topic: &'a str,
    position: Option<(i32, i64)>,
    payload: Cow<'a, [u8]>,
}

impl<'a> Source<'a> {
    fn direct(event: &'a NormalizedEvent) -> Self {
        Self {
            event_id: event
                .envelope()
                .ok()
                .map(|envelope| envelope.event_id.as_str()),
            topic: event.topic(),
            position: None,
            payload: Cow::Owned(event.encode()),
        }
    }

    fn kafka(record: &'a KafkaRecord) -> Self {
        Self {
            event_id: record.event_id.as_deref(),
            topic: &record.topic,
            position: Some((record.partition, record.offset)),
            payload: Cow::Borrowed(&record.payload),
        }
    }

    fn prepare(&self) -> Result<Prepared, StoreError> {
        let event = NormalizedEvent::decode(self.topic, &self.payload)?;
        Prepared::new(event, self.position)
    }
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let pool = PgPoolOptions::new()
            .min_connections(1)
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(5))
            .connect(database_url)
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Reads the whole table, because no index starts with the event ID. For tests and diagnosis.
    pub async fn has_consumed_event(&self, event_id: Uuid) -> Result<bool, StoreError> {
        let exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM market_data.consumed_events WHERE event_id = $1)",
        )
        .bind(event_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    /// Creates the partitions for the coming months. Rows without one go to the default partition.
    pub async fn ensure_partitions(&self) -> Result<(), StoreError> {
        answered(async {
            sqlx::query("SELECT market_data.ensure_monthly_partitions(2)")
                .execute(&self.pool)
                .await?;
            Ok(())
        })
        .await
    }

    /// Removes expired data in small steps beside ingestion. Each step runs even if another failed,
    /// because one that keeps failing must not let the other tables fill the disk.
    pub async fn run_retention(&self, retention_days: u32) -> Result<(), StoreError> {
        let quote_days = retention_days.min(RAW_QUOTE_DAYS);
        let results = [
            // The journal is first because it grows fastest, and because it refers to identities.
            (
                "journal",
                self.expire(
                    "DELETE FROM market_data.direct_event_journal WHERE sequence IN ( \
                       SELECT sequence FROM market_data.direct_event_journal \
                       WHERE recorded_at < now() - make_interval(days => $1) \
                       ORDER BY recorded_at LIMIT $2)",
                    retention_days.min(JOURNAL_DAYS),
                )
                .await,
            ),
            (
                "bars",
                self.expire_partitioned("bars", "window_start", retention_days)
                    .await,
            ),
            (
                "quotes",
                self.expire_partitioned("quotes", "observed_at", quote_days)
                    .await,
            ),
            (
                "feed measurements",
                self.expire_partitioned("feed_measurements", "measured_at", retention_days)
                    .await,
            ),
            // A month whose rows are in the default partition cannot get its own, so this runs after
            // expired rows have left it.
            ("partitions", self.ensure_partitions().await),
            // Quotes stay up to a month past their limit, and an identity must outlast its quote.
            (
                "event identities",
                self.expire(
                    "DELETE FROM market_data.consumed_events WHERE (occurred_at, event_id) IN ( \
                       SELECT occurred_at, event_id FROM market_data.consumed_events \
                       WHERE occurred_at < now() - make_interval(days => $1) \
                         AND consumed_at < now() - make_interval(days => $1) \
                       ORDER BY occurred_at, event_id LIMIT $2)",
                    retention_days.max(quote_days + 31).saturating_add(7),
                )
                .await,
            ),
            (
                "rejected events",
                self.expire(
                    "DELETE FROM market_data.rejected_events WHERE id IN ( \
                       SELECT id FROM market_data.rejected_events \
                       WHERE rejected_at < now() - make_interval(days => $1) \
                       ORDER BY id LIMIT $2)",
                    retention_days,
                )
                .await,
            ),
        ];
        let mut outcome = Ok(());
        for (step, result) in results {
            if let Err(error) = result {
                warn!(step, %error, "retention step failed");
                outcome = Err(error);
            }
        }
        outcome
    }

    async fn expire_partitioned(
        &self,
        table: &str,
        column: &str,
        days: u32,
    ) -> Result<(), StoreError> {
        // The default partition is normally empty, so this reads almost nothing.
        answered(async {
            sqlx::query(&format!(
                "DELETE FROM market_data.{table}_default \
                 WHERE {column} < now() - make_interval(days => $1)"
            ))
            .bind(interval_days(days))
            .execute(&self.pool)
            .await?;
            Ok(())
        })
        .await?;
        self.drop_expired_partitions(table, days).await
    }

    /// Runs a batched deletion until nothing expired is left. The statement must compare with
    /// `now()`: `clock_timestamp()` cannot bound an index scan, so the last batch would read it all.
    async fn expire(&self, statement: &str, days: u32) -> Result<(), StoreError> {
        loop {
            let removed = answered(async {
                Ok(sqlx::query(statement)
                    .bind(interval_days(days))
                    .bind(EXPIRY_BATCH as i64)
                    .execute(&self.pool)
                    .await?
                    .rows_affected())
            })
            .await?;
            if removed < EXPIRY_BATCH {
                return Ok(());
            }
            tokio::time::sleep(EXPIRY_PAUSE).await;
        }
    }

    /// Drops the monthly partitions that hold only expired rows, which is immediate at any size.
    async fn drop_expired_partitions(&self, table: &str, days: u32) -> Result<(), StoreError> {
        answered(async {
            // CASE keeps PostgreSQL from reading a date out of the default partition's name.
            let expired = sqlx::query_scalar::<_, String>(
                "SELECT child.relname::text FROM pg_inherits \
                 JOIN pg_class child ON child.oid = inhrelid \
                 WHERE inhparent = ('market_data.' || $1)::regclass \
                   AND CASE WHEN child.relname ~ '^[a-z_]+_[0-9]{4}_[0-9]{2}$' \
                     THEN to_date(right(child.relname::text, 7), 'YYYY_MM') + interval '1 month' \
                       <= clock_timestamp() - make_interval(days => $2) \
                     ELSE false END \
                 ORDER BY 1",
            )
            .bind(table)
            .bind(interval_days(days))
            .fetch_all(&self.pool)
            .await?;
            for partition in expired {
                let mut transaction = self.pool.begin().await?;
                // Dropping waits for running writes, and new ones wait behind it.
                sqlx::query("SET LOCAL lock_timeout = '5s'")
                    .execute(&mut *transaction)
                    .await?;
                sqlx::query(&format!("DROP TABLE market_data.{partition}"))
                    .execute(&mut *transaction)
                    .await?;
                transaction.commit().await?;
                info!(partition, "expired partition dropped");
            }
            Ok(())
        })
        .await
    }

    /// When the newest event was stored, so a restart does not make old prices look new.
    pub async fn last_stored_at(&self) -> Result<Option<DateTime<Utc>>, StoreError> {
        answered(async {
            Ok(sqlx::query_scalar::<_, DateTime<Utc>>(
                "SELECT consumed_at FROM market_data.consumed_events \
                 ORDER BY occurred_at DESC LIMIT 1",
            )
            .fetch_optional(&self.pool)
            .await?)
        })
        .await
    }

    /// Persists one event, or records it as rejected when it can never be stored.
    pub async fn persist_direct(
        &self,
        event: &NormalizedEvent,
    ) -> Result<PersistOutcome, StoreError> {
        answered(self.persist_source(&Source::direct(event), true)).await
    }

    /// Persists a batch in one transaction, returning one outcome per event in input order.
    /// Events found invalid beforehand are recorded as rejected. Either every other new event in
    /// the batch is stored or none is.
    pub async fn persist_direct_batch(
        &self,
        events: &[NormalizedEvent],
    ) -> Result<Vec<PersistOutcome>, StoreError> {
        let sources = events.iter().map(Source::direct).collect::<Vec<_>>();
        answered(self.persist_sources(&sources, true)).await
    }

    async fn persist_source(
        &self,
        source: &Source<'_>,
        journal: bool,
    ) -> Result<PersistOutcome, StoreError> {
        let result = match source.prepare() {
            Ok(prepared) => self.persist_prepared(prepared, journal).await,
            Err(error) => Err(error),
        };
        match result {
            Err(error) => match rejection(&error) {
                Some(reason) => self.reject(source, &reason).await,
                None => Err(error),
            },
            result => result,
        }
    }

    async fn persist_sources(
        &self,
        sources: &[Source<'_>],
        journal: bool,
    ) -> Result<Vec<PersistOutcome>, StoreError> {
        let mut outcomes = vec![PersistOutcome::Rejected; sources.len()];
        let mut indexes = Vec::with_capacity(sources.len());
        let mut batch = Vec::with_capacity(sources.len());
        for (index, source) in sources.iter().enumerate() {
            match source.prepare() {
                Ok(prepared) => {
                    indexes.push(index);
                    batch.push(prepared);
                }
                Err(error) => match rejection(&error) {
                    // Recorded durably before the caller can move past it.
                    Some(reason) => outcomes[index] = self.reject(source, &reason).await?,
                    None => return Err(error),
                },
            }
        }
        let stored = self.persist_prepared_batch(batch, journal).await?;
        for (index, outcome) in indexes.into_iter().zip(stored) {
            outcomes[index] = outcome;
        }
        Ok(outcomes)
    }

    async fn persist_prepared_batch(
        &self,
        batch: Vec<Prepared>,
        journal: bool,
    ) -> Result<Vec<PersistOutcome>, StoreError> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let mut identities = IdentityRows::default();
        for item in &batch {
            identities.push(item);
        }
        let mut transaction = self.pool.begin().await?;
        if journal {
            sqlx::query(JOURNAL_LOCK).execute(&mut *transaction).await?;
        }
        let mut inserted = identities.insert(&mut transaction).await?;

        let mut outcomes = Vec::with_capacity(batch.len());
        let mut bars = BarRows::default();
        let mut quotes = QuoteRows::default();
        let mut entries = JournalRows::default();
        for item in batch {
            // Removing the identity makes a repeat within the batch a duplicate of its first
            // occurrence.
            if !inserted.remove(&(item.event_id, item.occurred_at)) {
                outcomes.push(PersistOutcome::Duplicate);
                continue;
            }
            if journal {
                entries.push(&item);
            }
            match item.event {
                NormalizedEvent::Bar(event) => bars.push(item.event_id, item.occurred_at, event)?,
                NormalizedEvent::Quote(event) => {
                    quotes.push(item.event_id, item.occurred_at, event)?
                }
            }
            outcomes.push(PersistOutcome::Stored);
        }
        bars.insert(&mut transaction).await?;
        quotes.insert(&mut transaction).await?;
        entries.insert(&mut transaction).await?;
        transaction.commit().await?;
        Ok(outcomes)
    }

    pub async fn journal_start(&self, replay_capacity: usize) -> Result<i64, StoreError> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE((SELECT sequence FROM market_data.direct_event_journal ORDER BY sequence DESC OFFSET $1 LIMIT 1), 0)",
        )
        .bind(i64::try_from(replay_capacity).unwrap_or(i64::MAX))
        .fetch_one(&self.pool).await?)
    }

    pub async fn journal_after(
        &self,
        sequence: i64,
        limit: i64,
    ) -> Result<Vec<(i64, String, Vec<u8>)>, StoreError> {
        answered(async {
            Ok(sqlx::query_as::<_, (i64, String, Vec<u8>)>(
                "SELECT sequence, topic, payload FROM market_data.direct_event_journal WHERE sequence > $1 ORDER BY sequence LIMIT $2",
            )
            .bind(sequence)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?)
        })
        .await
    }

    pub async fn record_feed_measurement(
        &self,
        connected: bool,
        last_event_epoch: Option<i64>,
    ) -> Result<(), StoreError> {
        answered(async {
            sqlx::query(
                "INSERT INTO market_data.feed_measurements (measured_at, connected, last_event_at) \
                 VALUES (clock_timestamp(), $1, to_timestamp($2))",
            )
            .bind(connected)
            .bind(last_event_epoch.map(|value| value as f64))
            .execute(&self.pool)
            .await?;
            Ok(())
        })
        .await
    }

    async fn persist_prepared(
        &self,
        prepared: Prepared,
        journal: bool,
    ) -> Result<PersistOutcome, StoreError> {
        let Prepared {
            event,
            event_id,
            occurred_at,
            position,
        } = prepared;
        let topic = event.topic();
        let encoded = journal.then(|| event.encode());
        let mut transaction = self.pool.begin().await?;
        if journal {
            sqlx::query(JOURNAL_LOCK).execute(&mut *transaction).await?;
        }
        let inserted = sqlx::query(
            "INSERT INTO market_data.consumed_events \
             (event_id, topic, partition_id, offset_id, occurred_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (occurred_at, event_id) DO NOTHING",
        )
        .bind(event_id)
        .bind(topic)
        .bind(position.map(|value| value.0))
        .bind(position.map(|value| value.1))
        .bind(occurred_at)
        .execute(&mut *transaction)
        .await?;
        if inserted.rows_affected() == 0 {
            transaction.commit().await?;
            return Ok(PersistOutcome::Duplicate);
        }

        match event {
            NormalizedEvent::Bar(event) => {
                // Bars can outlast their identities by weeks, and a replayed one is already stored.
                sqlx::query(
                    "INSERT INTO market_data.bars \
                     (event_id, symbol, asset_class, interval_name, window_start, window_end, \
                      open_price, high_price, low_price, close_price, volume, trade_count, \
                      volume_weighted_price, provider_sequence, occurred_at) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7::numeric,$8::numeric,$9::numeric,$10::numeric, \
                             $11::numeric,$12,NULLIF($13,'')::numeric,$14,$15) \
                     ON CONFLICT DO NOTHING",
                )
                .bind(event_id)
                .bind(event.symbol)
                .bind(asset_name(event.asset_class))
                .bind(event.interval)
                .bind(timestamp(event.window_start.as_ref(), "window_start")?)
                .bind(timestamp(event.window_end.as_ref(), "window_end")?)
                .bind(event.open)
                .bind(event.high)
                .bind(event.low)
                .bind(event.close)
                .bind(event.volume)
                .bind(i64::try_from(event.trade_count).unwrap_or(i64::MAX))
                .bind(event.volume_weighted_price)
                .bind(i64::try_from(event.provider_sequence).unwrap_or(i64::MAX))
                .bind(occurred_at)
                .execute(&mut *transaction)
                .await?;
            }
            NormalizedEvent::Quote(event) => {
                sqlx::query(
                    "INSERT INTO market_data.quotes \
                     (event_id, symbol, asset_class, observed_at, bid_price, ask_price, bid_size, \
                      ask_size, conditions, tape, provider_sequence, occurred_at) \
                     VALUES ($1,$2,$3,$4,$5::numeric,$6::numeric,$7::numeric,$8::numeric,$9,$10,$11,$12)",
                )
                .bind(event_id)
                .bind(event.symbol)
                .bind(asset_name(event.asset_class))
                .bind(timestamp(event.observed_at.as_ref(), "observed_at")?)
                .bind(event.bid_price)
                .bind(event.ask_price)
                .bind(event.bid_size)
                .bind(event.ask_size)
                .bind(event.conditions)
                .bind(event.tape)
                .bind(i64::try_from(event.provider_sequence).unwrap_or(i64::MAX))
                .bind(occurred_at)
                .execute(&mut *transaction)
                .await?;
            }
        }
        if let Some(payload) = encoded {
            sqlx::query("INSERT INTO market_data.direct_event_journal (event_id, occurred_at, topic, payload) VALUES ($1, $2, $3, $4)")
                .bind(event_id).bind(occurred_at).bind(topic).bind(payload).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
        Ok(PersistOutcome::Stored)
    }

    async fn reject(
        &self,
        source: &Source<'_>,
        reason: &str,
    ) -> Result<PersistOutcome, StoreError> {
        // A retry can reject the same event again, which the position or the event ID detects.
        sqlx::query(
            "INSERT INTO market_data.rejected_events \
             (event_id, topic, partition_id, offset_id, reason, payload) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT DO NOTHING",
        )
        .bind(source.event_id)
        .bind(source.topic)
        .bind(source.position.map(|value| value.0))
        .bind(source.position.map(|value| value.1))
        .bind(reason)
        .bind(&*source.payload)
        .execute(&self.pool)
        .await?;
        Ok(PersistOutcome::Rejected)
    }
}

/// Why an event can never be stored, or `None` when the failure is worth retrying.
fn rejection(error: &StoreError) -> Option<String> {
    match error {
        StoreError::Event(error) => Some(error.to_string()),
        StoreError::EventId => Some(error.to_string()),
        StoreError::Database(error) => {
            let error = error.as_database_error()?;
            let code = error.code()?;
            // Class 22 is a value the column cannot hold and 23514 a failed check constraint. Both
            // depend only on the event, unlike a reused Kafka offset or a lost connection.
            (code.starts_with("22") || code == "23514")
                .then(|| error.message().chars().take(MAX_REASON).collect())
        }
        StoreError::Migration(_) | StoreError::Timeout => None,
    }
}

/// Compares decimal text. Rounding never reverses an order, so true is always right; a difference
/// too small to see is left for the database to refuse.
fn is_below(first: &str, second: &str) -> bool {
    matches!(
        (first.parse::<f64>(), second.parse::<f64>()),
        (Ok(first), Ok(second)) if first < second
    )
}

#[async_trait]
impl EventStore for PostgresStore {
    async fn persist(&self, record: &KafkaRecord) -> Result<PersistOutcome, StoreError> {
        answered(self.persist_source(&Source::kafka(record), false)).await
    }

    async fn persist_batch(
        &self,
        records: &[KafkaRecord],
    ) -> Result<Vec<PersistOutcome>, StoreError> {
        let sources = records.iter().map(Source::kafka).collect::<Vec<_>>();
        answered(self.persist_sources(&sources, false)).await
    }
}

fn interval_days(days: u32) -> i32 {
    i32::try_from(days).unwrap_or(i32::MAX)
}

fn asset_name(value: i32) -> &'static str {
    match AssetClass::try_from(value).unwrap_or(AssetClass::Unspecified) {
        AssetClass::Equity => "equity",
        AssetClass::Crypto => "crypto",
        AssetClass::Unspecified => "unspecified",
    }
}

fn bigint(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// One PostgreSQL array literal. UNNEST flattens nested arrays, so each row carries its own as text.
fn array_literal(items: &[String]) -> String {
    let mut literal = String::from("{");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            literal.push(',');
        }
        literal.push('"');
        for character in item.chars() {
            if matches!(character, '"' | '\\') {
                literal.push('\\');
            }
            literal.push(character);
        }
        literal.push('"');
    }
    literal.push('}');
    literal
}

#[derive(Default)]
struct IdentityRows {
    event_id: Vec<Uuid>,
    topic: Vec<&'static str>,
    partition_id: Vec<Option<i32>>,
    offset_id: Vec<Option<i64>>,
    occurred_at: Vec<DateTime<Utc>>,
}

impl IdentityRows {
    fn push(&mut self, item: &Prepared) {
        self.event_id.push(item.event_id);
        self.topic.push(item.event.topic());
        self.partition_id.push(item.position.map(|value| value.0));
        self.offset_id.push(item.position.map(|value| value.1));
        self.occurred_at.push(item.occurred_at);
    }

    /// Returns the identities that were new.
    async fn insert(
        self,
        transaction: &mut Transaction<'_, Postgres>,
    ) -> Result<HashSet<(Uuid, DateTime<Utc>)>, StoreError> {
        // Naming the conflict target keeps a reused Kafka offset an error instead of a silent skip.
        // A fixed insert order keeps two consumers replaying the same records from deadlocking.
        // Arrival order breaks ties, so a repeated event keeps the offset of its first copy.
        let rows = sqlx::query_as::<_, (Uuid, DateTime<Utc>)>(
            "INSERT INTO market_data.consumed_events \
             (event_id, topic, partition_id, offset_id, occurred_at) \
             SELECT event_id, topic, partition_id, offset_id, occurred_at \
             FROM UNNEST($1::uuid[], $2::text[], $3::integer[], $4::bigint[], $5::timestamptz[]) \
               WITH ORDINALITY \
               AS batch(event_id, topic, partition_id, offset_id, occurred_at, ord) \
             ORDER BY occurred_at, event_id, ord \
             ON CONFLICT (occurred_at, event_id) DO NOTHING \
             RETURNING event_id, occurred_at",
        )
        .bind(self.event_id)
        .bind(self.topic)
        .bind(self.partition_id)
        .bind(self.offset_id)
        .bind(self.occurred_at)
        .fetch_all(&mut **transaction)
        .await?;
        Ok(rows.into_iter().collect())
    }
}

#[derive(Default)]
struct BarRows {
    event_id: Vec<Uuid>,
    symbol: Vec<String>,
    asset_class: Vec<&'static str>,
    interval: Vec<String>,
    window_start: Vec<DateTime<Utc>>,
    window_end: Vec<DateTime<Utc>>,
    open: Vec<String>,
    high: Vec<String>,
    low: Vec<String>,
    close: Vec<String>,
    volume: Vec<String>,
    trade_count: Vec<i64>,
    volume_weighted_price: Vec<String>,
    provider_sequence: Vec<i64>,
    occurred_at: Vec<DateTime<Utc>>,
}

impl BarRows {
    fn push(
        &mut self,
        event_id: Uuid,
        occurred_at: DateTime<Utc>,
        event: MarketBarEvent,
    ) -> Result<(), StoreError> {
        self.window_start
            .push(timestamp(event.window_start.as_ref(), "window_start")?);
        self.window_end
            .push(timestamp(event.window_end.as_ref(), "window_end")?);
        self.event_id.push(event_id);
        self.symbol.push(event.symbol);
        self.asset_class.push(asset_name(event.asset_class));
        self.interval.push(event.interval);
        self.open.push(event.open);
        self.high.push(event.high);
        self.low.push(event.low);
        self.close.push(event.close);
        self.volume.push(event.volume);
        self.trade_count.push(bigint(event.trade_count));
        self.volume_weighted_price.push(event.volume_weighted_price);
        self.provider_sequence.push(bigint(event.provider_sequence));
        self.occurred_at.push(occurred_at);
        Ok(())
    }

    async fn insert(self, transaction: &mut Transaction<'_, Postgres>) -> Result<(), StoreError> {
        if self.event_id.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO market_data.bars \
             (event_id, symbol, asset_class, interval_name, window_start, window_end, \
              open_price, high_price, low_price, close_price, volume, trade_count, \
              volume_weighted_price, provider_sequence, occurred_at) \
             SELECT event_id, symbol, asset_class, interval_name, window_start, window_end, \
                    open::numeric, high::numeric, low::numeric, close::numeric, volume::numeric, \
                    trade_count, NULLIF(vwap, '')::numeric, provider_sequence, occurred_at \
             FROM UNNEST($1::uuid[], $2::text[], $3::text[], $4::text[], $5::timestamptz[], \
                         $6::timestamptz[], $7::text[], $8::text[], $9::text[], $10::text[], \
                         $11::text[], $12::bigint[], $13::text[], $14::bigint[], $15::timestamptz[]) \
               AS batch(event_id, symbol, asset_class, interval_name, window_start, window_end, \
                        open, high, low, close, volume, trade_count, vwap, provider_sequence, \
                        occurred_at) \
             ON CONFLICT DO NOTHING",
        )
        .bind(self.event_id)
        .bind(self.symbol)
        .bind(self.asset_class)
        .bind(self.interval)
        .bind(self.window_start)
        .bind(self.window_end)
        .bind(self.open)
        .bind(self.high)
        .bind(self.low)
        .bind(self.close)
        .bind(self.volume)
        .bind(self.trade_count)
        .bind(self.volume_weighted_price)
        .bind(self.provider_sequence)
        .bind(self.occurred_at)
        .execute(&mut **transaction)
        .await?;
        Ok(())
    }
}

#[derive(Default)]
struct QuoteRows {
    event_id: Vec<Uuid>,
    symbol: Vec<String>,
    asset_class: Vec<&'static str>,
    observed_at: Vec<DateTime<Utc>>,
    bid_price: Vec<String>,
    ask_price: Vec<String>,
    bid_size: Vec<String>,
    ask_size: Vec<String>,
    conditions: Vec<String>,
    tape: Vec<String>,
    provider_sequence: Vec<i64>,
    occurred_at: Vec<DateTime<Utc>>,
}

impl QuoteRows {
    fn push(
        &mut self,
        event_id: Uuid,
        occurred_at: DateTime<Utc>,
        event: MarketQuoteEvent,
    ) -> Result<(), StoreError> {
        self.observed_at
            .push(timestamp(event.observed_at.as_ref(), "observed_at")?);
        self.event_id.push(event_id);
        self.symbol.push(event.symbol);
        self.asset_class.push(asset_name(event.asset_class));
        self.bid_price.push(event.bid_price);
        self.ask_price.push(event.ask_price);
        self.bid_size.push(event.bid_size);
        self.ask_size.push(event.ask_size);
        self.conditions.push(array_literal(&event.conditions));
        self.tape.push(event.tape);
        self.provider_sequence.push(bigint(event.provider_sequence));
        self.occurred_at.push(occurred_at);
        Ok(())
    }

    async fn insert(self, transaction: &mut Transaction<'_, Postgres>) -> Result<(), StoreError> {
        if self.event_id.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO market_data.quotes \
             (event_id, symbol, asset_class, observed_at, bid_price, ask_price, bid_size, \
              ask_size, conditions, tape, provider_sequence, occurred_at) \
             SELECT event_id, symbol, asset_class, observed_at, bid_price::numeric, \
                    ask_price::numeric, bid_size::numeric, ask_size::numeric, \
                    conditions::text[], tape, provider_sequence, occurred_at \
             FROM UNNEST($1::uuid[], $2::text[], $3::text[], $4::timestamptz[], $5::text[], \
                         $6::text[], $7::text[], $8::text[], $9::text[], $10::text[], \
                         $11::bigint[], $12::timestamptz[]) \
               AS batch(event_id, symbol, asset_class, observed_at, bid_price, ask_price, \
                        bid_size, ask_size, conditions, tape, provider_sequence, occurred_at)",
        )
        .bind(self.event_id)
        .bind(self.symbol)
        .bind(self.asset_class)
        .bind(self.observed_at)
        .bind(self.bid_price)
        .bind(self.ask_price)
        .bind(self.bid_size)
        .bind(self.ask_size)
        .bind(self.conditions)
        .bind(self.tape)
        .bind(self.provider_sequence)
        .bind(self.occurred_at)
        .execute(&mut **transaction)
        .await?;
        Ok(())
    }
}

#[derive(Default)]
struct JournalRows {
    event_id: Vec<Uuid>,
    occurred_at: Vec<DateTime<Utc>>,
    topic: Vec<&'static str>,
    payload: Vec<Vec<u8>>,
}

impl JournalRows {
    fn push(&mut self, item: &Prepared) {
        self.event_id.push(item.event_id);
        self.occurred_at.push(item.occurred_at);
        self.topic.push(item.event.topic());
        self.payload.push(item.event.encode());
    }

    async fn insert(self, transaction: &mut Transaction<'_, Postgres>) -> Result<(), StoreError> {
        if self.event_id.is_empty() {
            return Ok(());
        }
        // Ordered, so journal sequences follow the order in which events arrived.
        sqlx::query(
            "INSERT INTO market_data.direct_event_journal (event_id, occurred_at, topic, payload) \
             SELECT event_id, occurred_at, topic, payload \
             FROM UNNEST($1::uuid[], $2::timestamptz[], $3::text[], $4::bytea[]) \
               WITH ORDINALITY AS batch(event_id, occurred_at, topic, payload, ord) \
             ORDER BY ord",
        )
        .bind(self.event_id)
        .bind(self.occurred_at)
        .bind(self.topic)
        .bind(self.payload)
        .execute(&mut **transaction)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_certain_difference_counts_as_below() {
        assert!(is_below("0", "189.5"));
        assert!(is_below("1.01", "1.02"));
        assert!(!is_below("1.02", "1.01"));
        assert!(!is_below("1.0", "1"));
        assert!(!is_below("1.0000000000000000001", "1.0000000000000000002"));
        assert!(!is_below("not-a-price", "1"));
    }
}
