use chrono::Utc;
use prometheus::{
    Encoder, Histogram, HistogramOpts, IntCounter, IntGauge, Opts, Registry, TextEncoder,
};
use thiserror::Error;

use crate::persistence::PersistOutcome;

#[derive(Clone, Debug)]
pub struct Metrics {
    registry: Registry,
    pub ingest_queue_depth: IntGauge,
    pub ingest_queue_capacity: IntGauge,
    pub publish_batch_size: Histogram,
    pub publish_duration_seconds: Histogram,
    pub publish_retries: IntCounter,
    pub upstream_frames: IntCounter,
    pub journal_fanout_rows: IntCounter,
    pub journal_cursor: IntGauge,
    pub consume_batch_size: Histogram,
    pub consume_persist_duration_seconds: Histogram,

    pub ingested: IntCounter,
    pub published: IntCounter,
    pub persisted: IntCounter,
    pub duplicates: IntCounter,
    pub rejected: IntCounter,
    pub malformed: IntCounter,
    /// Unix time of the newest stored event. The price alarm is raised from its age.
    pub last_stored: IntGauge,
    pub feeds_disconnected: IntGauge,
    pub active_streams: IntGauge,
    pub stream_lagged_events: IntCounter,
    pub upstream_reconnects: IntCounter,
}

#[derive(Debug, Error)]
pub enum MetricsError {
    #[error("metric registration failed: {0}")]
    Registration(#[from] prometheus::Error),
    #[error("metric encoding failed: {0}")]
    Encoding(#[from] std::io::Error),
    #[error("metric output was not UTF-8")]
    Utf8(#[from] std::string::FromUtf8Error),
}

impl Metrics {
    pub fn new() -> Result<Self, MetricsError> {
        let registry = Registry::new();
        let ingested = counter("market_ingested_events_total", "Normalized provider events")?;
        let published = counter(
            "market_published_events_total",
            "Events acknowledged by the configured transport",
        )?;
        let persisted = counter(
            "market_persisted_events_total",
            "PostgreSQL-persisted events",
        )?;
        let duplicates = counter(
            "market_duplicate_events_total",
            "Idempotently ignored events",
        )?;
        let rejected = counter("market_rejected_events_total", "Explicitly rejected events")?;
        let malformed = counter(
            "market_malformed_events_total",
            "Provider events skipped because they could not be read",
        )?;
        let last_stored = IntGauge::with_opts(Opts::new(
            "market_last_stored_timestamp_seconds",
            "Unix time at which the newest event was stored",
        ))?;
        let feeds_disconnected = IntGauge::with_opts(Opts::new(
            "market_feeds_disconnected",
            "Configured provider feeds that are not subscribed",
        ))?;
        let active_streams = IntGauge::with_opts(Opts::new(
            "market_active_streams",
            "Currently authenticated SSE streams",
        ))?;
        let stream_lagged_events = counter(
            "market_stream_lagged_events_total",
            "Events explicitly reported as skipped to slow SSE consumers",
        )?;
        let upstream_reconnects = counter(
            "market_upstream_reconnects_total",
            "Alpaca reconnect attempts",
        )?;
        registry.register(Box::new(ingested.clone()))?;
        registry.register(Box::new(published.clone()))?;
        registry.register(Box::new(persisted.clone()))?;
        registry.register(Box::new(duplicates.clone()))?;
        registry.register(Box::new(rejected.clone()))?;
        registry.register(Box::new(malformed.clone()))?;
        registry.register(Box::new(last_stored.clone()))?;
        registry.register(Box::new(feeds_disconnected.clone()))?;
        registry.register(Box::new(active_streams.clone()))?;
        registry.register(Box::new(stream_lagged_events.clone()))?;
        registry.register(Box::new(upstream_reconnects.clone()))?;
        let ingest_queue_depth = IntGauge::with_opts(Opts::new(
            "market_ingest_queue_depth",
            "Queued normalized events sampled when a batch is taken",
        ))?;
        registry.register(Box::new(ingest_queue_depth.clone()))?;
        let ingest_queue_capacity = IntGauge::with_opts(Opts::new(
            "market_ingest_queue_capacity",
            "Configured ingestion queue capacity",
        ))?;
        registry.register(Box::new(ingest_queue_capacity.clone()))?;
        let publish_batch_size = Histogram::with_opts(
            HistogramOpts::new(
                "market_publish_batch_size",
                "Events in each ingestion batch",
            )
            .buckets(vec![1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0]),
        )?;
        registry.register(Box::new(publish_batch_size.clone()))?;
        let publish_duration_seconds = Histogram::with_opts(
            HistogramOpts::new(
                "market_publish_duration_seconds",
                "Duration of one transport publish attempt including failed attempts",
            )
            .buckets(vec![
                0.0001, 0.0005, 0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 30.0,
            ]),
        )?;
        registry.register(Box::new(publish_duration_seconds.clone()))?;
        let publish_retries = IntCounter::with_opts(Opts::new(
            "market_publish_retries_total",
            "Failed publish attempts retained for retry",
        ))?;
        registry.register(Box::new(publish_retries.clone()))?;
        let upstream_frames = IntCounter::with_opts(Opts::new(
            "market_upstream_frames_total",
            "Upstream text frames including control and malformed frames",
        ))?;
        registry.register(Box::new(upstream_frames.clone()))?;
        let journal_fanout_rows = IntCounter::with_opts(Opts::new(
            "market_journal_fanout_rows_total",
            "Journal rows processed for fanout",
        ))?;
        registry.register(Box::new(journal_fanout_rows.clone()))?;
        let journal_cursor = IntGauge::with_opts(Opts::new(
            "market_journal_cursor",
            "Last journal sequence processed for fanout",
        ))?;
        registry.register(Box::new(journal_cursor.clone()))?;
        let consume_batch_size = Histogram::with_opts(
            HistogramOpts::new(
                "market_consume_batch_size",
                "Kafka records taken together for persistence",
            )
            .buckets(vec![
                1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0,
            ]),
        )?;
        registry.register(Box::new(consume_batch_size.clone()))?;
        let consume_persist_duration_seconds = Histogram::with_opts(
            HistogramOpts::new(
                "market_consume_persist_duration_seconds",
                "Duration of one Kafka consumer persistence attempt",
            )
            .buckets(vec![
                0.0001, 0.0005, 0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 30.0,
            ]),
        )?;
        registry.register(Box::new(consume_persist_duration_seconds.clone()))?;
        Ok(Self {
            ingest_queue_depth,
            ingest_queue_capacity,
            publish_batch_size,
            publish_duration_seconds,
            publish_retries,
            upstream_frames,
            journal_fanout_rows,
            journal_cursor,
            consume_batch_size,
            consume_persist_duration_seconds,

            registry,
            ingested,
            published,
            persisted,
            duplicates,
            rejected,
            malformed,
            last_stored,
            feeds_disconnected,
            active_streams,
            stream_lagged_events,
            upstream_reconnects,
        })
    }

    pub fn record(&self, outcome: PersistOutcome) {
        match outcome {
            PersistOutcome::Stored => {
                self.persisted.inc();
                self.last_stored.set(Utc::now().timestamp());
            }
            PersistOutcome::Duplicate => self.duplicates.inc(),
            PersistOutcome::Rejected => self.rejected.inc(),
        }
    }

    pub fn encode(&self) -> Result<String, MetricsError> {
        let mut output = Vec::new();
        TextEncoder::new().encode(&self.registry.gather(), &mut output)?;
        Ok(String::from_utf8(output)?)
    }
}

fn counter(name: &str, help: &str) -> Result<IntCounter, prometheus::Error> {
    IntCounter::with_opts(Opts::new(name, help))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stored_event_makes_prices_current() {
        let metrics = Metrics::new().unwrap();
        metrics.record(PersistOutcome::Duplicate);
        metrics.record(PersistOutcome::Rejected);
        assert_eq!(metrics.last_stored.get(), 0);
        metrics.record(PersistOutcome::Stored);
        assert!(metrics.last_stored.get() > 0);
    }

    #[test]
    fn pipeline_observations_are_registered_and_shared_across_clones() {
        let metrics = Metrics::new().unwrap();
        let shared = metrics.clone();
        shared.ingest_queue_capacity.set(256);
        shared.ingest_queue_depth.set(42);
        shared.publish_batch_size.observe(10.0);
        shared.publish_duration_seconds.observe(0.01);
        shared.publish_retries.inc();
        shared.upstream_frames.inc();
        shared.journal_fanout_rows.inc_by(10);
        shared.journal_cursor.set(99);
        shared.consume_batch_size.observe(100.0);
        shared.consume_persist_duration_seconds.observe(0.02);
        let encoded = metrics.encode().unwrap();
        for expected in [
            "market_ingest_queue_capacity 256",
            "market_ingest_queue_depth 42",
            "market_publish_batch_size_count 1",
            "market_publish_duration_seconds_count 1",
            "market_publish_retries_total 1",
            "market_upstream_frames_total 1",
            "market_journal_fanout_rows_total 10",
            "market_journal_cursor 99",
            "market_consume_batch_size_count 1",
            "market_consume_persist_duration_seconds_count 1",
        ] {
            assert!(encoded.contains(expected), "missing {expected}");
        }
    }
}
