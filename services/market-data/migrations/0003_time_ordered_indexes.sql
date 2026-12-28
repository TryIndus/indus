-- Event IDs are random UUIDs, so an index led by event_id touches a different page for almost every
-- insert, and PostgreSQL logs each touched page in full after every checkpoint. These indexes lead
-- with time (or symbol and time) instead, so inserts stay on a few recent pages at any table size.
-- occurred_at is part of the hashed event identity, so (occurred_at, event_id) detects the same
-- duplicates as event_id alone.
--
-- Building them blocks writes, not reads. On a large table, create them first with
-- CREATE INDEX CONCURRENTLY as described in docs/runbooks/market-data.md.
CREATE UNIQUE INDEX IF NOT EXISTS consumed_events_identity_idx
  ON market_data.consumed_events (occurred_at, event_id);
CREATE UNIQUE INDEX IF NOT EXISTS consumed_events_offset_idx
  ON market_data.consumed_events (topic, partition_id, offset_id)
  WHERE offset_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS quotes_symbol_observed_event_idx
  ON market_data.quotes (symbol, observed_at, event_id);
CREATE UNIQUE INDEX IF NOT EXISTS bars_symbol_window_event_idx
  ON market_data.bars (symbol, interval_name, window_start, event_id);

ALTER TABLE market_data.direct_event_journal ADD COLUMN IF NOT EXISTS occurred_at timestamptz;
CREATE UNIQUE INDEX IF NOT EXISTS direct_event_journal_identity_idx
  ON market_data.direct_event_journal (occurred_at, event_id)
  WHERE occurred_at IS NOT NULL;
