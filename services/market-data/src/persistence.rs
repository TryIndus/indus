use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use thiserror::Error;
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
}

const JOURNAL_LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtext('market_data.direct_event_journal'))";

#[async_trait]
pub trait EventStore: Send + Sync {
    async fn persist(&self, record: &KafkaRecord) -> Result<PersistOutcome, StoreError>;
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let pool = PgPoolOptions::new()
            .min_connections(1)
            .max_connections(10)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect(database_url)
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    pub async fn has_consumed_event(&self, event_id: Uuid) -> Result<bool, StoreError> {
        let exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM market_data.consumed_events WHERE event_id = $1)",
        )
        .bind(event_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    pub async fn run_retention(&self, retention_days: u32) -> Result<(), StoreError> {
        sqlx::query("SELECT market_data.ensure_monthly_partitions(2)")
            .execute(&self.pool)
            .await?;
        sqlx::query("SELECT market_data.apply_retention($1)")
            .bind(i32::try_from(retention_days).unwrap_or(i32::MAX))
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM market_data.direct_event_journal WHERE recorded_at < clock_timestamp() - make_interval(days => $1)")
            .bind(i32::try_from(retention_days).unwrap_or(i32::MAX))
            .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn persist_direct(
        &self,
        event: &NormalizedEvent,
    ) -> Result<PersistOutcome, StoreError> {
        let validated = NormalizedEvent::decode(event.topic(), &event.encode())?;
        self.persist_validated(validated, event.topic(), None, true)
            .await
    }

    /// Persists a batch in one transaction, returning one outcome per event in input order.
    /// Either every new event in the batch is stored or none is.
    pub async fn persist_direct_batch(
        &self,
        events: &[NormalizedEvent],
    ) -> Result<Vec<PersistOutcome>, StoreError> {
        let mut ids = Vec::with_capacity(events.len());
        let mut topics = Vec::with_capacity(events.len());
        let mut occurred = Vec::with_capacity(events.len());
        let mut payloads = Vec::with_capacity(events.len());
        let mut validated = Vec::with_capacity(events.len());
        for event in events {
            let payload = event.encode();
            let event = NormalizedEvent::decode(event.topic(), &payload)?;
            let (event_id, occurred_at) = identity(&event)?;
            ids.push(event_id);
            topics.push(event.topic());
            occurred.push(occurred_at);
            payloads.push(payload);
            validated.push(event);
        }

        let mut transaction = self.pool.begin().await?;
        sqlx::query(JOURNAL_LOCK).execute(&mut *transaction).await?;
        let mut inserted = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO market_data.consumed_events (event_id, topic, occurred_at) \
             SELECT * FROM UNNEST($1::uuid[], $2::text[], $3::timestamptz[]) \
             ON CONFLICT (event_id) DO NOTHING RETURNING event_id",
        )
        .bind(&ids)
        .bind(&topics)
        .bind(&occurred)
        .fetch_all(&mut *transaction)
        .await?
        .into_iter()
        .collect::<HashSet<_>>();

        let mut outcomes = Vec::with_capacity(events.len());
        let mut bars = BarRows::default();
        let mut quotes = QuoteRows::default();
        let mut journal = JournalRows::default();
        for (index, event) in validated.into_iter().enumerate() {
            // Removing the ID makes a repeat within the batch a duplicate of its first occurrence.
            if !inserted.remove(&ids[index]) {
                outcomes.push(PersistOutcome::Duplicate);
                continue;
            }
            match event {
                NormalizedEvent::Bar(event) => bars.push(ids[index], occurred[index], event)?,
                NormalizedEvent::Quote(event) => quotes.push(ids[index], occurred[index], event)?,
            }
            journal.event_id.push(ids[index]);
            journal.topic.push(topics[index]);
            journal.payload.push(std::mem::take(&mut payloads[index]));
            outcomes.push(PersistOutcome::Stored);
        }
        bars.insert(&mut transaction).await?;
        quotes.insert(&mut transaction).await?;
        journal.insert(&mut transaction).await?;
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
        Ok(sqlx::query_as::<_, (i64, String, Vec<u8>)>(
            "SELECT sequence, topic, payload FROM market_data.direct_event_journal WHERE sequence > $1 ORDER BY sequence LIMIT $2",
        )
        .bind(sequence).bind(limit).fetch_all(&self.pool).await?)
    }

    pub async fn record_feed_measurement(
        &self,
        connected: bool,
        last_event_epoch: Option<i64>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO market_data.feed_measurements (measured_at, connected, last_event_at) \
             VALUES (clock_timestamp(), $1, to_timestamp($2))",
        )
        .bind(connected)
        .bind(last_event_epoch.map(|value| value as f64))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn persist_validated(
        &self,
        event: NormalizedEvent,
        topic: &str,
        position: Option<(i32, i64)>,
        journal: bool,
    ) -> Result<PersistOutcome, StoreError> {
        let (event_id, occurred_at) = identity(&event)?;
        let market_timestamp = match &event {
            NormalizedEvent::Bar(event) => timestamp(event.window_start.as_ref(), "window_start")
                .and_then(|_| timestamp(event.window_end.as_ref(), "window_end")),
            NormalizedEvent::Quote(event) => timestamp(event.observed_at.as_ref(), "observed_at"),
        };
        if let Err(error) = market_timestamp {
            return Err(StoreError::Event(error));
        }
        let encoded = journal.then(|| event.encode());
        let mut transaction = self.pool.begin().await?;
        if journal {
            sqlx::query(JOURNAL_LOCK).execute(&mut *transaction).await?;
        }
        let inserted = sqlx::query(
            "INSERT INTO market_data.consumed_events \
             (event_id, topic, partition_id, offset_id, occurred_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (event_id) DO NOTHING",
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
                sqlx::query(
                    "INSERT INTO market_data.bars \
                     (event_id, symbol, asset_class, interval_name, window_start, window_end, \
                      open_price, high_price, low_price, close_price, volume, trade_count, \
                      volume_weighted_price, provider_sequence, occurred_at) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7::numeric,$8::numeric,$9::numeric,$10::numeric, \
                             $11::numeric,$12,NULLIF($13,'')::numeric,$14,$15)",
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
            sqlx::query("INSERT INTO market_data.direct_event_journal (event_id, topic, payload) VALUES ($1, $2, $3)")
                .bind(event_id).bind(topic).bind(payload).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
        Ok(PersistOutcome::Stored)
    }

    async fn reject(
        &self,
        record: &KafkaRecord,
        reason: &str,
    ) -> Result<PersistOutcome, StoreError> {
        sqlx::query(
            "INSERT INTO market_data.rejected_events \
             (event_id, topic, partition_id, offset_id, reason, payload) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (topic, partition_id, offset_id) DO NOTHING",
        )
        .bind(record.event_id.as_deref())
        .bind(&record.topic)
        .bind(record.partition)
        .bind(record.offset)
        .bind(reason)
        .bind(&record.payload)
        .execute(&self.pool)
        .await?;
        Ok(PersistOutcome::Rejected)
    }
}

#[async_trait]
impl EventStore for PostgresStore {
    async fn persist(&self, record: &KafkaRecord) -> Result<PersistOutcome, StoreError> {
        let event = match NormalizedEvent::decode(&record.topic, &record.payload) {
            Ok(event) => event,
            Err(error) => return self.reject(record, &error.to_string()).await,
        };
        match self
            .persist_validated(
                event,
                &record.topic,
                Some((record.partition, record.offset)),
                false,
            )
            .await
        {
            Err(StoreError::Event(error)) => self.reject(record, &error.to_string()).await,
            Err(StoreError::EventId) => self.reject(record, &StoreError::EventId.to_string()).await,
            result => result,
        }
    }
}

fn asset_name(value: i32) -> &'static str {
    match AssetClass::try_from(value).unwrap_or(AssetClass::Unspecified) {
        AssetClass::Equity => "equity",
        AssetClass::Crypto => "crypto",
        AssetClass::Unspecified => "unspecified",
    }
}

fn identity(event: &NormalizedEvent) -> Result<(Uuid, DateTime<Utc>), StoreError> {
    let envelope = event.envelope()?;
    let event_id = Uuid::parse_str(&envelope.event_id).map_err(|_| StoreError::EventId)?;
    let occurred_at = timestamp(envelope.occurred_at.as_ref(), "occurred_at")?;
    Ok((event_id, occurred_at))
}

fn bigint(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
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
                        occurred_at)",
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
    /// One JSON array per row, because UNNEST flattens nested PostgreSQL arrays.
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
        self.conditions
            .push(serde_json::json!(event.conditions).to_string());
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
                    ARRAY(SELECT value FROM jsonb_array_elements_text(conditions::jsonb) \
                          WITH ORDINALITY AS item(value, ord) ORDER BY ord), \
                    tape, provider_sequence, occurred_at \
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
    topic: Vec<&'static str>,
    payload: Vec<Vec<u8>>,
}

impl JournalRows {
    async fn insert(self, transaction: &mut Transaction<'_, Postgres>) -> Result<(), StoreError> {
        if self.event_id.is_empty() {
            return Ok(());
        }
        // Ordered, so journal sequences follow the order in which events arrived.
        sqlx::query(
            "INSERT INTO market_data.direct_event_journal (event_id, topic, payload) \
             SELECT event_id, topic, payload \
             FROM UNNEST($1::uuid[], $2::text[], $3::bytea[]) \
               WITH ORDINALITY AS batch(event_id, topic, payload, ord) \
             ORDER BY ord",
        )
        .bind(self.event_id)
        .bind(self.topic)
        .bind(self.payload)
        .execute(&mut **transaction)
        .await?;
        Ok(())
    }
}
