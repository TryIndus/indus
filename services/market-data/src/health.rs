use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};

use chrono::Utc;
use serde::Serialize;

use crate::provider::FeedKind;

#[derive(Debug, Default)]
pub struct ServiceHealth {
    database_ready: AtomicBool,
    kafka_ready: AtomicBool,
    postgres_transport: AtomicBool,
    /// One bit per feed. The feeds connect separately, so one must not report for the other.
    required_feeds: AtomicU8,
    connected_feeds: AtomicU8,
    last_upstream_event: AtomicI64,
    shutting_down: AtomicBool,
}

#[derive(Debug, Serialize)]
pub struct Readiness {
    pub ready: bool,
    pub database: &'static str,
    pub kafka: &'static str,
    pub transport: &'static str,
    pub transport_mode: &'static str,
    pub upstream: &'static str,
}

impl ServiceHealth {
    pub fn set_database_ready(&self, value: bool) {
        self.database_ready.store(value, Ordering::Relaxed);
    }

    pub fn set_kafka_ready(&self, value: bool) {
        self.kafka_ready.store(value, Ordering::Relaxed);
    }

    pub fn set_postgres_transport(&self, value: bool) {
        self.postgres_transport.store(value, Ordering::Relaxed);
    }

    pub fn require_feed(&self, feed: FeedKind) {
        self.required_feeds.fetch_or(feed.bit(), Ordering::Relaxed);
    }

    pub fn set_feed_connected(&self, feed: FeedKind, value: bool) {
        if value {
            self.connected_feeds.fetch_or(feed.bit(), Ordering::Relaxed);
        } else {
            self.connected_feeds
                .fetch_and(!feed.bit(), Ordering::Relaxed);
        }
    }

    pub fn feed_connected(&self, feed: FeedKind) -> bool {
        self.connected_feeds.load(Ordering::Relaxed) & feed.bit() != 0
    }

    /// Required feeds that are not subscribed right now.
    pub fn disconnected_feeds(&self) -> u32 {
        let required = self.required_feeds.load(Ordering::Relaxed);
        let connected = self.connected_feeds.load(Ordering::Relaxed);
        (required & !connected).count_ones()
    }

    pub fn record_upstream_event(&self) {
        self.last_upstream_event
            .store(Utc::now().timestamp(), Ordering::Relaxed);
    }

    pub fn mark_shutting_down(&self) {
        self.shutting_down.store(true, Ordering::Relaxed);
    }

    pub fn is_live(&self) -> bool {
        !self.shutting_down.load(Ordering::Relaxed)
    }

    /// Whether requests can be served. The provider is reported but not required: without it streams
    /// still open and say that prices are stale, and restarting or hiding the service cannot help.
    pub fn readiness(&self) -> Readiness {
        let database = self.database_ready.load(Ordering::Relaxed);
        let kafka = self.kafka_ready.load(Ordering::Relaxed);
        let postgres_transport = self.postgres_transport.load(Ordering::Relaxed);
        Readiness {
            ready: database && kafka && self.is_live(),
            database: state(database),
            kafka: if postgres_transport {
                "disabled"
            } else {
                state(kafka)
            },
            transport: state(kafka),
            transport_mode: if postgres_transport {
                "postgres"
            } else {
                "kafka"
            },
            upstream: if self.required_feeds.load(Ordering::Relaxed) == 0 {
                "disabled"
            } else {
                state(self.upstream_connected())
            },
        }
    }

    pub fn last_upstream_event(&self) -> Option<i64> {
        match self.last_upstream_event.load(Ordering::Relaxed) {
            0 => None,
            value => Some(value),
        }
    }

    /// True when at least one feed is required and every required feed is subscribed.
    pub fn upstream_connected(&self) -> bool {
        self.required_feeds.load(Ordering::Relaxed) != 0 && self.disconnected_feeds() == 0
    }
}

fn state(value: bool) -> &'static str {
    if value { "ready" } else { "unavailable" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_requires_the_database_and_transport_but_only_reports_the_provider() {
        let health = ServiceHealth::default();

        let initial = health.readiness();
        assert!(!initial.ready);
        assert_eq!(initial.database, "unavailable");
        assert_eq!(initial.kafka, "unavailable");
        assert_eq!(initial.upstream, "disabled");

        health.set_database_ready(true);
        health.set_kafka_ready(true);
        assert!(health.readiness().ready);

        health.require_feed(FeedKind::Equity);
        assert!(health.readiness().ready);
        assert_eq!(health.readiness().upstream, "unavailable");

        health.set_feed_connected(FeedKind::Equity, true);
        assert_eq!(health.readiness().upstream, "ready");
        assert!(health.upstream_connected());

        health.set_kafka_ready(false);
        assert!(!health.readiness().ready);
    }

    #[test]
    fn a_connected_feed_does_not_hide_a_disconnected_one() {
        let health = ServiceHealth::default();
        assert!(!health.upstream_connected());
        health.require_feed(FeedKind::Equity);
        health.require_feed(FeedKind::Crypto);
        assert_eq!(health.disconnected_feeds(), 2);

        health.set_feed_connected(FeedKind::Crypto, true);
        assert_eq!(health.disconnected_feeds(), 1);
        assert!(!health.upstream_connected());

        health.set_feed_connected(FeedKind::Equity, true);
        assert!(health.upstream_connected());

        health.set_feed_connected(FeedKind::Equity, false);
        assert_eq!(health.disconnected_feeds(), 1);
        assert_eq!(health.readiness().upstream, "unavailable");
    }

    #[test]
    fn shutdown_and_upstream_event_state_are_observable() {
        let health = ServiceHealth::default();
        assert!(health.is_live());
        assert_eq!(health.last_upstream_event(), None);

        health.record_upstream_event();
        assert!(
            health
                .last_upstream_event()
                .is_some_and(|timestamp| timestamp > 0)
        );

        health.mark_shutting_down();
        assert!(!health.is_live());
        assert!(!health.readiness().ready);
    }
}
