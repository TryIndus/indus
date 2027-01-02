# Market Data Service Architecture

## Boundary

`services/market-data` is the concurrency-sensitive boundary between Alpaca, Kafka, market-data PostgreSQL tables, and browser SSE connections.

Alpaca equity and crypto WebSockets are separate upstream connections, and each one's state is tracked separately. A feed counts as connected only after Alpaca confirms its subscription. An error message from Alpaca, such as a refused sign-in or too many connections, ends the connection and is retried with a growing delay. Because a feed can legitimately be quiet for hours, the service pings every 20 seconds and replaces a connection that has sent nothing for 90 seconds. A malformed event is counted and skipped without losing the others in its frame. Both adapters normalize captured provider payloads into `MarketBarEvent` and `MarketQuoteEvent` protobuf messages. Decimal values remain strings in the event contract and become bounded PostgreSQL numeric values only at persistence. Stock and slash-delimited crypto symbols share one validation rule.

## Delivery and ordering

Provider events enter a bounded channel so downstream failure applies backpressure instead of growing memory without limit. A deterministic UUIDv5 event ID and idempotency key are derived from provider identity fields, making fixture and production replays duplicate-safe.

Batches adapt to load. A batch waits up to 10 ms to reach 100 events, and takes up to 500 when they are already queued, so a backlog is cleared in fewer transactions.

The producer uses Kafka idempotence, `acks=all`, delivery confirmations, and a transaction per bounded batch. It enqueues the batch in arrival order, waits for the broker to confirm every record, then commits. A failed delivery or commit aborts the transaction, a commit or abort that timed out is resumed, and the batch remains in memory and is retried; no live SSE event is emitted until Kafka commits it. Consumers use `read_committed`, disable automatic offset storage and commits, and persist the records already fetched, up to 1,000, in one PostgreSQL transaction that is retried until it succeeds. The transaction inserts the event identities before the partitioned domain rows. Only then is the position after the last record of each partition committed synchronously. If the database refuses a batch because an event in it is invalid, the consumer persists and commits its records one at a time, so every valid record is stored and the invalid one is set aside. Blocking Kafka calls run outside the async runtime, because a service with one core has one thread for everything else.

This is intentionally at-least-once across Kafka and PostgreSQL. A crash after the database commit but before the offset commit replays that batch; `market_data.consumed_events` converts its records to recorded duplicates. Out-of-order records remain valid because bars and quotes are keyed by event time, not arrival order. Unsupported topics, schema versions, malformed protobuf payloads, and events the database can never hold are persisted in `market_data.rejected_events` with topic, partition, offset, reason, and raw bytes before their offsets advance. There is no path that acknowledges and silently discards a Kafka record.

The checked-in optimized runtime and production GitOps configuration select `EVENT_TRANSPORT=postgres`; live configuration is verified separately through the deployment runbook. Kafka on MSK remains a supported alternative (`EVENT_TRANSPORT=kafka`). PostgreSQL transport commits the same normalized stock and crypto events directly to `consumed_events`, a bar or quote, and `direct_event_journal`. Each bounded batch is one PostgreSQL transaction with one statement per table, and journal sequences follow arrival order. If the database refuses a batch because an event in it is invalid, the service persists that batch one event at a time, so every valid event is stored and the invalid one is set aside in `rejected_events`. Direct rows, including rejected ones, have no Kafka partition or offset. A transaction advisory lock serializes journal commits so polling pods cannot skip an earlier uncommitted sequence. Every pod polls the bounded journal every 250 ms, reads again at once after a full page of 1,000 rows, and fans committed events into its local SSE hub; the journal also seeds the replay buffer after restart. Duplicate event IDs do not create a second row or SSE event. Provider backpressure remains bounded and database failure retains the current batch for retry.

An event is set aside only when storing it can never succeed: it cannot be decoded, its ask price is below its bid price (a quote with a bid but no ask arrives with an ask of zero), or the database reports invalid data or a failed check constraint. A quote set aside this way is not journaled, so with PostgreSQL transport it does not reach live streams. Every other failure, including a lost connection or a reused Kafka offset, is retried and holds later events back. A database that does not answer within 45 seconds counts as a lost connection.

## Storage and retention

Bars, quotes, and feed measurements are monthly range-partitioned. The service creates the previous, current, and next two monthly partitions during migration and maintenance; the default partitions preserve availability across a missed maintenance window. Symbol/time indexes support bounded historical reads.

Every index on event data leads with time, or with symbol and time. Event IDs are random UUIDs, so an index led by the ID would touch a different page for almost every insert, and PostgreSQL logs each touched page in full after every checkpoint; that cost grows with the table. An event is therefore identified by `(occurred_at, event_id)`. The occurrence time is part of the hashed identity, so this detects the same duplicates as the ID alone. Journal rows reference that pair and are deleted with it. Lookups by event ID alone have no index and are for diagnosis only.

The market-data writer owns its schema, while public schema and object privileges are revoked.

Retention runs in the background at startup and daily, and its failure never stops ingestion. Bars, feed measurements, and rejected events follow `MARKET_RETENTION_DAYS`; raw quotes are capped at 30 days. The journal, which repeats every stored event for live streams, is capped at 3 days. Bars, quotes, and feed measurements expire by dropping a monthly partition once every row in it has expired, so they can stay up to a month longer. Other tables expire in batches of 5,000 rows, because a statement that removes a whole day outlasts the production database's 30-second statement timeout. Each cleanup step runs even if another fails, and the journal goes first. Consumed event identities remain at least seven days longer, and always outlast quotes, to protect the replay boundary; a bar replayed after its identity expired is ignored. Archive required production data to S3 before shortening retention or dropping a partition.

## Streaming and authentication

The React client uses `fetch`, not `EventSource`, so access tokens remain in the authorization header. The Rust boundary validates issuer, audience, expiry, signature algorithm, and subject. Cognito RS256 keys are loaded from JWKS and refreshed on an unknown key ID. Local verification uses isolated disposable signing keys.

Concurrent streams are limited per subject and globally. Leases are released when the response disconnects. Each symbol has a bounded broadcast channel and replay buffer. Reconnect cursors replay events when possible; cursor eviction and slow-consumer lag are explicit `gap` events. Heartbeats keep connections observable, while an empty or delayed feed emits `stale` without inventing a market price.

## AWS compatibility

The librdkafka context supports MSK Serverless IAM through SASL/OAUTHBEARER. Tokens come from the AWS default credential chain, including EKS workload identity, and refresh without a long-lived Kafka username or password. Runtime configuration supplies `KAFKA_SECURITY_PROTOCOL=SASL_SSL`, `KAFKA_SASL_MECHANISM=OAUTHBEARER`, `AWS_REGION`, broker addresses, and least-privilege `kafka-cluster` permissions.

Structured JSON logs carry event, topic, partition, offset, and correlation metadata without tokens or provider payloads. Prometheus counters cover ingestion, publication, persistence, duplicates, rejections, stream gaps, reconnects, and active streams. Liveness changes during shutdown. Readiness requires the database and the event transport; the provider is reported in the response but not required, because without it streams still open and say that prices are stale. Feed age remains a per-stream signal because an open market connection can legitimately be quiet outside active windows.

If a background task ends unexpectedly, the process exits so that its supervisor restarts it, instead of answering requests without receiving prices. At shutdown the service closes open streams, which reconnect elsewhere, and stores the events it has already received.

`market_last_stored_timestamp_seconds` is the time the newest event was stored, and is read from the database at startup so that restarts do not reset it. `market_feeds_disconnected` counts configured feeds without a confirmed subscription. On the optimized host both feed the production alarms described in the [market-data runbook](../runbooks/market-data.md#production-alarms).

### Pipeline capacity telemetry

`/metrics` exposes transport acknowledgements through `market_published_events_total`.
Direct PostgreSQL and Kafka consumer outcomes both increment persisted, duplicate and
rejected counters only after the corresponding persistence call succeeds.

The ingestion queue capacity is fixed at startup; depth is sampled after each batch
is taken, not continuously. `market_publish_batch_size` records each batch once.
`market_publish_duration_seconds` measures every publish attempt, including failures;
`market_publish_retries_total` counts failed attempts retained for retry.
`market_upstream_frames_total` counts text frames before parsing, including control
and malformed frames. No event, symbol or subject identifiers are metric labels.

Direct journal fanout exposes processed rows and the last processed sequence through
`market_journal_fanout_rows_total` and `market_journal_cursor`. Subtract the latter
from the database journal maximum to measure lag; sequence gaps are possible.
`market_consume_batch_size` records the Kafka records taken together, and
`market_consume_persist_duration_seconds` measures each attempt to persist a batch, or a
single record after a refused batch, including failures and excluding offset commit time. Histograms use seconds
except batch size, which counts events. These metrics do not establish capacity
without a measured source ledger and post-drain reconciliation.
