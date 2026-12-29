use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use tokio::{sync::watch, time};
use tracing::warn;

use crate::{
    event::NormalizedEvent,
    health::ServiceHealth,
    kafka::{EventPublisher, KafkaError},
    metrics::Metrics,
    persistence::{PostgresStore, StoreError},
    streaming::{FANOUT_YIELD, StreamHub},
};

const JOURNAL_PAGE: usize = 1000;
const JOURNAL_RETRY: Duration = Duration::from_secs(1);

pub struct PostgresPublisher {
    store: Arc<PostgresStore>,
    metrics: Metrics,
}

impl PostgresPublisher {
    pub fn new(store: Arc<PostgresStore>, metrics: Metrics) -> Self {
        Self { store, metrics }
    }
}

#[async_trait]
impl EventPublisher for PostgresPublisher {
    async fn publish(&self, events: &[NormalizedEvent]) -> Result<(), KafkaError> {
        match self.store.persist_direct_batch(events).await {
            Ok(outcomes) => {
                for outcome in outcomes {
                    self.metrics.record(outcome);
                }
                return Ok(());
            }
            // The database was not reached or did not answer, so the caller retries the batch.
            Err(error) if error.is_unreachable() => return Err(error.into()),
            // One event the database cannot hold fails the whole batch. Persisting individually
            // stores the others and records that one as rejected.
            Err(error) => {
                warn!(%error, count = events.len(), "batch was refused; persisting events individually");
            }
        }
        for event in events {
            self.metrics.record(self.store.persist_direct(event).await?);
        }
        Ok(())
    }
}

pub async fn run_journal_fanout(
    store: Arc<PostgresStore>,
    hub: Arc<StreamHub>,
    health: Arc<ServiceHealth>,
    metrics: Metrics,
    replay_capacity: usize,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), StoreError> {
    let mut cursor = store.journal_start(replay_capacity).await?;
    metrics.journal_cursor.set(cursor);
    let mut polling = time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { return Ok(()); }
            }
            _ = polling.tick() => {
                let rows = match store.journal_after(cursor, JOURNAL_PAGE as i64).await {
                    Ok(rows) => rows,
                    // The cursor is kept. Starting over would send old prices again as if they were
                    // new, and skip any that no longer fit in the replay buffer.
                    Err(error) => {
                        health.set_kafka_ready(false);
                        warn!(%error, "journal could not be read; retrying from the same position");
                        polling.reset_after(JOURNAL_RETRY);
                        continue;
                    }
                };
                if rows.len() == JOURNAL_PAGE {
                    // More rows are probably waiting, so read on instead of falling behind.
                    polling.reset_immediately();
                }
                for (index, (sequence, topic, payload)) in rows.into_iter().enumerate() {
                    match NormalizedEvent::decode(&topic, &payload).and_then(|event| event.live_event()) {
                        Ok(event) => hub.publish(event),
                        Err(error) => warn!(%error, sequence, "persisted market event could not be fanned out"),
                    }
                    cursor = sequence;
                    metrics.journal_fanout_rows.inc();
                    metrics.journal_cursor.set(cursor);
                    if (index + 1) % FANOUT_YIELD == 0 {
                        tokio::task::yield_now().await;
                    }
                }
                health.set_kafka_ready(true);
            }
        }
    }
}
