use std::{
    collections::HashMap,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use aws_config::Region;
use aws_msk_iam_sasl_signer::generate_auth_token;
use futures::FutureExt;
use rdkafka::{
    ClientConfig, ClientContext, Message, Offset, TopicPartitionList,
    client::OAuthToken,
    consumer::{CommitMode, Consumer, ConsumerContext, StreamConsumer},
    message::{BorrowedMessage, Header, Headers, OwnedHeaders},
    producer::{FutureProducer, FutureRecord, Producer, ProducerContext},
    util::Timeout,
};
use thiserror::Error;
use tokio::{
    runtime::Handle,
    sync::{Mutex, watch},
    task, time,
};
use tracing::{error, info, warn};

use crate::{
    config::KafkaConfig,
    event::{BARS_TOPIC, NormalizedEvent, QUOTES_TOPIC},
    health::ServiceHealth,
    metrics::Metrics,
    persistence::{EventStore, PersistOutcome},
};

/// Records persisted in one transaction. A crash can replay at most this many stored records, which
/// are then recorded as duplicates.
const CONSUME_BATCH: usize = 1000;

#[derive(Clone, Debug)]
pub struct KafkaRecord {
    pub topic: String,
    pub payload: Vec<u8>,
    pub event_id: Option<String>,
    pub partition: i32,
    pub offset: i64,
}

#[derive(Debug, Error)]
pub enum KafkaError {
    #[error("Kafka configuration failed: {0}")]
    Configuration(#[from] rdkafka::error::KafkaError),
    #[error("Kafka delivery failed: {0}")]
    Delivery(String),
    #[error("Kafka transaction failed: {0}")]
    Transaction(String),
    #[error("event metadata is invalid: {0}")]
    Event(String),
    #[error("direct event persistence failed: {0}")]
    Persistence(#[from] crate::persistence::StoreError),
    #[error("blocking Kafka call failed: {0}")]
    Task(#[from] task::JoinError),
}

pub struct KafkaContext {
    aws_region: Option<Region>,
    runtime: Handle,
}

impl KafkaContext {
    fn new(aws_region: Option<&str>) -> Self {
        Self {
            aws_region: aws_region.map(|value| Region::new(value.to_owned())),
            runtime: Handle::current(),
        }
    }
}

impl ClientContext for KafkaContext {
    const ENABLE_REFRESH_OAUTH_TOKEN: bool = true;

    fn generate_oauth_token(
        &self,
        _oauthbearer_config: Option<&str>,
    ) -> Result<OAuthToken, Box<dyn std::error::Error>> {
        let region = self
            .aws_region
            .clone()
            .ok_or("AWS_REGION is required for OAUTHBEARER")?;
        let runtime = self.runtime.clone();
        let join = thread::spawn(move || {
            runtime.block_on(async {
                time::timeout(Duration::from_secs(10), generate_auth_token(region)).await
            })
        });
        let (token, lifetime_ms) = join.join().map_err(|_| "MSK IAM signer panicked")???;
        Ok(OAuthToken {
            token,
            principal_name: String::new(),
            lifetime_ms,
        })
    }
}

impl ProducerContext for KafkaContext {
    type DeliveryOpaque = ();

    fn delivery(
        &self,
        _delivery_result: &rdkafka::message::DeliveryResult<'_>,
        _delivery_opaque: Self::DeliveryOpaque,
    ) {
    }
}

impl ConsumerContext for KafkaContext {}

#[async_trait]
pub trait EventPublisher: Send + Sync {
    async fn publish(&self, events: &[NormalizedEvent]) -> Result<(), KafkaError>;
}

pub struct KafkaPublisher {
    producer: FutureProducer<KafkaContext>,
    /// Held for a whole transaction. A call that timed out must be repeated before anything else.
    unfinished: Mutex<Option<TransactionCall>>,
}

#[derive(Clone, Copy, Debug)]
enum TransactionCall {
    Commit,
    Abort,
}

impl KafkaPublisher {
    pub fn new(config: &KafkaConfig) -> Result<Self, KafkaError> {
        let mut client = base_config(config);
        client
            .set("enable.idempotence", "true")
            .set("acks", "all")
            .set("max.in.flight.requests.per.connection", "5")
            // Batches are already formed upstream, so waiting for more records only adds latency.
            .set("linger.ms", "0")
            .set("message.send.max.retries", "2147483647")
            .set("delivery.timeout.ms", "30000")
            .set("transaction.timeout.ms", "30000")
            .set("transactional.id", &config.transactional_id);
        let producer: FutureProducer<KafkaContext> =
            client.create_with_context(KafkaContext::new(config.aws_region.as_deref()))?;
        producer
            .init_transactions(Timeout::After(Duration::from_secs(15)))
            .map_err(|error| KafkaError::Transaction(error.to_string()))?;
        Ok(Self {
            producer,
            unfinished: Mutex::new(None),
        })
    }

    /// Enqueues the whole batch in order, then waits for the broker to confirm every record.
    async fn deliver(&self, events: &[NormalizedEvent]) -> Result<(), KafkaError> {
        let mut deliveries = Vec::with_capacity(events.len());
        for event in events {
            let envelope = event
                .envelope()
                .map_err(|error| KafkaError::Event(error.to_string()))?;
            let payload = event.encode();
            let headers = OwnedHeaders::new()
                .insert(Header {
                    key: "event_id",
                    value: Some(envelope.event_id.as_bytes()),
                })
                .insert(Header {
                    key: "schema_version",
                    value: Some(envelope.schema_version.to_string().as_bytes()),
                })
                .insert(Header {
                    key: "correlation_id",
                    value: Some(envelope.correlation_id.as_bytes()),
                });
            let record = FutureRecord::to(event.topic())
                .key(event.symbol())
                .payload(&payload)
                .headers(headers);
            // A full local queue fails the batch, which is retried whole, so order is preserved.
            let delivery = self
                .producer
                .send_result(record)
                .map_err(|(error, _)| KafkaError::Delivery(error.to_string()))?;
            deliveries.push(delivery);
        }
        for delivery in deliveries {
            delivery
                .await
                .map_err(|_| KafkaError::Delivery("delivery report was lost".into()))?
                .map_err(|(error, _)| KafkaError::Delivery(error.to_string()))?;
        }
        Ok(())
    }
}

#[async_trait]
impl EventPublisher for KafkaPublisher {
    async fn publish(&self, events: &[NormalizedEvent]) -> Result<(), KafkaError> {
        if events.is_empty() {
            return Ok(());
        }
        let mut unfinished = self.unfinished.lock().await;
        if let Some(call) = *unfinished {
            // If an earlier commit now succeeds, publishing its batch again only adds duplicates.
            let result = self.finish(call, &mut unfinished).await;
            if unfinished.is_some() {
                return result;
            }
        }
        self.producer
            .begin_transaction()
            .map_err(|error| KafkaError::Transaction(error.to_string()))?;
        match self.deliver(events).await {
            Ok(()) => self.finish(TransactionCall::Commit, &mut unfinished).await,
            Err(error) => {
                let _ = self.finish(TransactionCall::Abort, &mut unfinished).await;
                Err(error)
            }
        }
    }
}

impl KafkaPublisher {
    async fn finish(
        &self,
        call: TransactionCall,
        unfinished: &mut Option<TransactionCall>,
    ) -> Result<(), KafkaError> {
        *unfinished = Some(call);
        let producer = self.producer.clone();
        // librdkafka blocks the calling thread, and the service may have one for all async work.
        let (result, left) = task::spawn_blocking(move || match call {
            TransactionCall::Commit => commit(&producer),
            TransactionCall::Abort => abort(&producer),
        })
        .await?;
        *unfinished = left;
        result
    }
}

type Finished = (Result<(), KafkaError>, Option<TransactionCall>);

fn commit(producer: &FutureProducer<KafkaContext>) -> Finished {
    // Delivery is reported just before librdkafka stops counting the message as in flight. Committing
    // within that gap makes the flush inside commit_transaction sit out a fixed 100 ms poll.
    let settled = Instant::now() + Duration::from_millis(50);
    while producer.in_flight_count() > 0 && Instant::now() < settled {
        thread::sleep(Duration::from_micros(50));
    }
    match producer.commit_transaction(Timeout::After(Duration::from_secs(15))) {
        Ok(()) => (Ok(()), None),
        Err(error) => {
            // A commit that timed out is still running, and librdkafka refuses to abort it.
            let left = if is_retriable(&error) {
                Some(TransactionCall::Commit)
            } else {
                abort(producer).1
            };
            (Err(KafkaError::Transaction(error.to_string())), left)
        }
    }
}

fn abort(producer: &FutureProducer<KafkaContext>) -> Finished {
    match producer.abort_transaction(Timeout::After(Duration::from_secs(5))) {
        Ok(()) => (Ok(()), None),
        Err(error) => {
            warn!(%error, "Kafka transaction could not be aborted");
            let left = is_retriable(&error).then_some(TransactionCall::Abort);
            (Err(KafkaError::Transaction(error.to_string())), left)
        }
    }
}

fn is_retriable(error: &rdkafka::error::KafkaError) -> bool {
    matches!(error, rdkafka::error::KafkaError::Transaction(error) if error.is_retriable())
}

pub async fn run_consumer<S: EventStore + 'static>(
    config: KafkaConfig,
    store: Arc<S>,
    metrics: Metrics,
    health: Arc<ServiceHealth>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), KafkaError> {
    let mut client = base_config(&config);
    client
        .set("group.id", &config.group_id)
        .set("enable.auto.commit", "false")
        .set("enable.auto.offset.store", "false")
        .set("auto.offset.reset", "earliest")
        .set("isolation.level", "read_committed")
        // A fetch that arrives while a transaction is committing can miss it and wait this long.
        .set("fetch.wait.max.ms", "50")
        .set("session.timeout.ms", "10000");
    let consumer: Arc<StreamConsumer<KafkaContext>> =
        Arc::new(client.create_with_context(KafkaContext::new(config.aws_region.as_deref()))?);
    consumer.subscribe(&[BARS_TOPIC, QUOTES_TOPIC])?;
    health.set_kafka_ready(true);
    info!(group_id = config.group_id, "Kafka consumer started");

    loop {
        let first = tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
                continue;
            }
            received = consumer.recv() => received,
        };
        let (records, failure) = drain_ready(&consumer, first);
        if !records.is_empty() {
            metrics.consume_batch_size.observe(records.len() as f64);
            if !store_and_commit(&consumer, store.as_ref(), &metrics, &records, &mut shutdown)
                .await?
            {
                break;
            }
        }
        if let Some(error) = failure {
            warn!(%error, "Kafka receive failed");
            health.set_kafka_ready(false);
            time::sleep(Duration::from_millis(500)).await;
            health.set_kafka_ready(true);
        }
    }
    health.set_kafka_ready(false);
    Ok(())
}

/// Takes the records librdkafka already holds, up to the batch limit, without waiting for more.
fn drain_ready<'a>(
    consumer: &'a StreamConsumer<KafkaContext>,
    first: Result<BorrowedMessage<'a>, rdkafka::error::KafkaError>,
) -> (Vec<KafkaRecord>, Option<rdkafka::error::KafkaError>) {
    let mut records = Vec::new();
    let mut next = Some(first);
    while let Some(received) = next {
        match received {
            Ok(message) => records.push(KafkaRecord {
                topic: message.topic().to_owned(),
                payload: message.payload().unwrap_or_default().to_vec(),
                event_id: header_value(message.headers(), "event_id"),
                partition: message.partition(),
                offset: message.offset(),
            }),
            // Records received before the error must still be stored.
            Err(error) => return (records, Some(error)),
        }
        next = if records.len() < CONSUME_BATCH {
            consumer.recv().now_or_never()
        } else {
            None
        };
    }
    (records, None)
}

/// Stores every record, then commits their offsets. Returns false when shutdown interrupted the
/// work, in which case the uncommitted records are delivered again.
async fn store_and_commit<S: EventStore>(
    consumer: &Arc<StreamConsumer<KafkaContext>>,
    store: &S,
    metrics: &Metrics,
    records: &[KafkaRecord],
    shutdown: &mut watch::Receiver<bool>,
) -> Result<bool, KafkaError> {
    loop {
        let timer = metrics.consume_persist_duration_seconds.start_timer();
        let outcome = store.persist_batch(records).await;
        timer.observe_duration();
        match outcome {
            Ok(outcomes) => {
                for outcome in outcomes {
                    count(metrics, outcome);
                }
                commit_offsets(consumer, records).await?;
                return Ok(true);
            }
            Err(error) if error.is_unreachable() => {
                error!(%error, count = records.len(), "batch persistence failed; offsets are not committed");
                if stopped_while_waiting(shutdown).await {
                    return Ok(false);
                }
            }
            // One invalid event fails the whole batch. Persisting individually stores the valid
            // events ahead of it and reports the event that is at fault.
            Err(error) => {
                warn!(%error, count = records.len(), "batch was refused; persisting records individually");
                break;
            }
        }
    }
    for record in records {
        if !persist_until_stored(store, metrics, record, shutdown).await {
            return Ok(false);
        }
        commit_offsets(consumer, std::slice::from_ref(record)).await?;
    }
    Ok(true)
}

/// Retries every second until the record is stored. Returns false when shutdown came first.
async fn persist_until_stored<S: EventStore>(
    store: &S,
    metrics: &Metrics,
    record: &KafkaRecord,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    loop {
        let timer = metrics.consume_persist_duration_seconds.start_timer();
        let outcome = store.persist(record).await;
        timer.observe_duration();
        match outcome {
            Ok(outcome) => {
                count(metrics, outcome);
                return true;
            }
            Err(error) => {
                error!(%error, topic = record.topic, partition = record.partition, offset = record.offset, "persistence failed; offset is not committed");
                if stopped_while_waiting(shutdown).await {
                    return false;
                }
            }
        }
    }
}

async fn stopped_while_waiting(shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = time::sleep(Duration::from_secs(1)) => false,
        changed = shutdown.changed() => changed.is_err() || *shutdown.borrow(),
    }
}

fn count(metrics: &Metrics, outcome: PersistOutcome) {
    match outcome {
        PersistOutcome::Stored => metrics.persisted.inc(),
        PersistOutcome::Duplicate => metrics.duplicates.inc(),
        PersistOutcome::Rejected => metrics.rejected.inc(),
    }
}

/// Call this only when every record in `records` is durable.
async fn commit_offsets(
    consumer: &Arc<StreamConsumer<KafkaContext>>,
    records: &[KafkaRecord],
) -> Result<(), KafkaError> {
    let offsets = next_offsets(records)?;
    let consumer = consumer.clone();
    // The synchronous commit blocks its thread until the broker answers.
    task::spawn_blocking(move || consumer.commit(&offsets, CommitMode::Sync)).await??;
    Ok(())
}

/// The position after the last record of each partition.
fn next_offsets(records: &[KafkaRecord]) -> Result<TopicPartitionList, KafkaError> {
    let mut next = HashMap::<(&str, i32), i64>::new();
    for record in records {
        let offset = next
            .entry((record.topic.as_str(), record.partition))
            .or_default();
        *offset = (*offset).max(record.offset + 1);
    }
    let mut offsets = TopicPartitionList::with_capacity(next.len());
    for ((topic, partition), offset) in next {
        offsets.add_partition_offset(topic, partition, Offset::Offset(offset))?;
    }
    Ok(offsets)
}

fn base_config(config: &KafkaConfig) -> ClientConfig {
    let mut client = ClientConfig::new();
    client
        .set("bootstrap.servers", &config.bootstrap_servers)
        .set("security.protocol", &config.security_protocol)
        .set("client.id", "indus-market-data");
    if let Some(value) = &config.sasl_mechanism {
        client.set("sasl.mechanism", value);
    }
    if let Some(value) = &config.sasl_username {
        client.set("sasl.username", value);
    }
    if let Some(value) = &config.sasl_password {
        client.set("sasl.password", value);
    }
    if let Some(value) = &config.ssl_ca_location {
        client.set("ssl.ca.location", value);
    }
    client
}

fn header_value<H: Headers>(headers: Option<&H>, key: &str) -> Option<String> {
    let headers = headers?;
    (0..headers.count()).find_map(|index| {
        let header = headers.get(index);
        (header.key == key)
            .then(|| {
                header
                    .value
                    .map(|value| String::from_utf8_lossy(value).into_owned())
            })
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> KafkaConfig {
        KafkaConfig {
            bootstrap_servers: "broker:9092".into(),
            transactional_id: "producer-1".into(),
            group_id: "consumer-1".into(),
            security_protocol: "SASL_SSL".into(),
            sasl_mechanism: Some("OAUTHBEARER".into()),
            sasl_username: None,
            sasl_password: None,
            ssl_ca_location: Some("/etc/ssl/certs/ca.pem".into()),
            aws_region: Some("us-east-1".into()),
        }
    }

    #[test]
    fn applies_transport_configuration_without_static_credentials() {
        let client = base_config(&config());
        assert_eq!(client.get("bootstrap.servers"), Some("broker:9092"));
        assert_eq!(client.get("security.protocol"), Some("SASL_SSL"));
        assert_eq!(client.get("sasl.mechanism"), Some("OAUTHBEARER"));
        assert_eq!(client.get("ssl.ca.location"), Some("/etc/ssl/certs/ca.pem"));
        assert_eq!(client.get("sasl.username"), None);
        assert_eq!(client.get("sasl.password"), None);
    }

    #[test]
    fn commits_the_position_after_the_last_record_of_each_partition() {
        let record = |topic: &str, partition, offset| KafkaRecord {
            topic: topic.into(),
            payload: Vec::new(),
            event_id: None,
            partition,
            offset,
        };
        let offsets = next_offsets(&[
            record(QUOTES_TOPIC, 0, 41),
            record(BARS_TOPIC, 0, 7),
            record(QUOTES_TOPIC, 0, 43),
            record(QUOTES_TOPIC, 1, 0),
        ])
        .unwrap();
        assert_eq!(offsets.count(), 3);
        for (topic, partition, expected) in [
            (QUOTES_TOPIC, 0, 44),
            (BARS_TOPIC, 0, 8),
            (QUOTES_TOPIC, 1, 1),
        ] {
            assert_eq!(
                offsets.find_partition(topic, partition).unwrap().offset(),
                Offset::Offset(expected)
            );
        }
    }

    #[test]
    fn extracts_trace_headers_without_assuming_utf8_payloads() {
        let headers = OwnedHeaders::new()
            .insert(Header {
                key: "event_id",
                value: Some("event-1"),
            })
            .insert(Header {
                key: "binary",
                value: Some(&[0xff_u8][..]),
            });
        assert_eq!(
            header_value(Some(&headers), "event_id"),
            Some("event-1".into())
        );
        assert_eq!(header_value(Some(&headers), "missing"), None);
        assert_eq!(header_value::<OwnedHeaders>(None, "event_id"), None);
    }
}
