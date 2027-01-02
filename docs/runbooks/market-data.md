# Market Data Service Runbook

## Local startup

Prerequisites are Rust 1.96 and Docker Compose v2. No live provider or production identity credential is needed for fixture verification.

Start PostgreSQL, Redpanda, topic initialization, and the service:

```bash
docker compose --profile distributed up --detach --wait postgres redpanda
docker compose --profile distributed run --rm redpanda-init
docker compose --profile distributed up --detach --build --wait market-data
```

The service listens only on `127.0.0.1:18081`; Redpanda listens on `127.0.0.1:19092`. Compose disables Alpaca ingestion, expects the Supabase-compatible `authenticated` audience, and uses a disposable local JWT secret. To use a local Supabase access token, set `MARKET_JWT_HS256_SECRET` to that disposable project's signing secret before startup. Never use a deployed signing secret in this profile.

```bash
curl --fail http://127.0.0.1:18081/health/live
curl --fail http://127.0.0.1:18081/health/ready
curl --fail http://127.0.0.1:18081/metrics
```

Start the application profile as well to exercise its fetch-based stream client:

```bash
docker compose --profile application --profile distributed up --build
```

## Verification and replay

Run the stable verifier:

```bash
bash scripts/verify-market-data.sh
```

Replay a reviewed captured fixture through the same normalization and transactional producer path:

```bash
KAFKA_BOOTSTRAP_SERVERS=127.0.0.1:19092 \
KAFKA_SECURITY_PROTOCOL=PLAINTEXT \
cargo run --locked --manifest-path services/market-data/Cargo.toml --bin replay -- \
  services/market-data/tests/fixtures/alpaca_equity.json equity
```

Replay is deterministic. Repeating the command produces the same event IDs, and the PostgreSQL writer records duplicates instead of creating second domain rows.

## Failure response

- `health/ready` reports `database=unavailable`: stop ingestion traffic, restore PostgreSQL connectivity, and confirm migrations before restarting. Kafka offsets do not advance while persistence fails.
- `health/ready` reports `kafka=unavailable`: inspect broker reachability, transaction permissions, consumer-group permissions, and OAuth refresh logs. The bounded provider pipeline applies backpressure while an uncommitted batch retries.
- `stale` SSE events increase: confirm supported market hours, Alpaca subscription acknowledgements, upstream heartbeats, and reconnect logs before treating a quiet closed-market feed as an incident.
- `market_stream_lagged_events_total` increases: a client is slower than the bounded stream buffer. The client receives an explicit gap and should reconnect with `Last-Event-ID` or fetch a bounded snapshot.
- rejected events increase (`market_rejected_events_total`): group `market_data.rejected_events` by `reason`. An ask below the bid can be a genuine crossed or one-sided quote. Investigate any other reason, or a sudden rise, as a contract or schema mismatch; the raw event stays in the table until `MARKET_RETENTION_DAYS` passes.

- `health/ready` reports `upstream=unavailable`: a feed has no confirmed subscription. The log line `upstream feed failed` gives Alpaca's code and reason. Code 402 means wrong credentials; 406 means another process is using the same Alpaca account.
- `market_malformed_events_total` increases: Alpaca sent an event the service could not read. Compare the field named in the log with Alpaca's current message format.

Never log or paste tokens, Alpaca credentials, raw provider payloads, or MSK OAuth values into an incident record.

## Production alarms

The optimized host sends three readings to CloudWatch every minute (`infra/optimized/runtime/report-health.sh`). Each alarm emails `alert_email_addresses` when it starts and when it ends, and also starts when readings stop arriving.

| Alarm | Starts when | First checks |
| --- | --- | --- |
| `indus-optimized-price-age` | No new price stored for 15 minutes | `docker compose ps`, then the market-data log for `publish failed`, then `/health/ready` |
| `indus-optimized-price-feed` | A feed has been disconnected for 15 minutes | The market-data log for `upstream feed failed` |
| `indus-optimized-site` | The site or its API has not answered for 5 minutes | `docker compose ps`, then the proxy and API logs |

The price alarm relies on a crypto symbol in `MARKET_SYMBOLS`, because crypto trades at all hours. With only stocks configured it would start every night. A stock feed that stays subscribed but sends nothing does not raise an alarm, because that is normal outside trading hours.

If all three start together, the host or its reporting is down. Check `systemctl status indus-health-report.timer` and `journalctl -u indus-health-report.service`.

## Upgrading to time-ordered indexes

Migration 0003 replaces the indexes that lead with the event ID. It runs when the service starts and blocks market-data writes while the indexes build. Check the size first:

```sql
SELECT relname, n_live_tup, pg_size_pretty(pg_total_relation_size(relid))
FROM pg_stat_user_tables WHERE schemaname = 'market_data' ORDER BY n_live_tup DESC;
```

Below about a million rows, deploy normally. Above that, startup can outlast the container health check, so build the indexes beforehand while the current version keeps running. The migration then finds them and only changes the catalog:

```sql
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS consumed_events_identity_idx
  ON market_data.consumed_events (occurred_at, event_id);
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS consumed_events_offset_idx
  ON market_data.consumed_events (topic, partition_id, offset_id) WHERE offset_id IS NOT NULL;
```

`quotes` and `bars` are partitioned, so build the same index on each large partition; the migration attaches a matching one instead of rebuilding it:

```sql
CREATE UNIQUE INDEX CONCURRENTLY ON market_data.quotes_YYYY_MM (symbol, observed_at, event_id);
CREATE UNIQUE INDEX CONCURRENTLY ON market_data.bars_YYYY_MM (symbol, interval_name, window_start, event_id);
```

An interrupted concurrent build leaves an invalid index. Drop it and build it again before deploying.

**The previous image cannot run after this migration.** It refuses to start against a newer schema, and its duplicate check names a constraint that no longer exists. Take a snapshot before deploying, and recover from a problem with a forward fix. The migration is one transaction, so an upgrade interrupted before it commits leaves the previous image usable. When a release fails, the optimized-host installer restores the previous images but keeps a healthy new market-data image for this reason. In a rolling deployment the old pod stops storing events once the migration commits, so prefer replacing all pods at once.

## Retention and rollback

The service removes expired rows at startup and daily, in small steps. It logs `retention maintenance failed` when a run stops early; the next run continues. The SQL function `market_data.apply_retention` is used only by images older than this behavior. Archive required raw history before reducing `MARKET_RETENTION_DAYS`, which must be between 7 and 3650. Do not manually delete consumer identities ahead of retained data.

For a stream incident, stop new ingestion, route traffic to the last known-good service image, allow the writer to drain committed Kafka records, and preserve market-data tables and offsets for reconciliation. Do not drop partitions or topics during the rollback window.

Stop local services without deleting their volumes:

```bash
docker compose --profile distributed down
```
