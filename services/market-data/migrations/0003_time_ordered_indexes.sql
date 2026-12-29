-- Event IDs are random UUIDs, so an index led by event_id touches a different page for almost every
-- insert, and PostgreSQL logs each touched page in full after every checkpoint. These indexes lead
-- with time (or symbol and time) instead, so inserts stay on a few recent pages at any table size.
-- occurred_at is part of the hashed event identity, so (occurred_at, event_id) detects the same
-- duplicates as event_id alone.
--
-- Building them blocks writes, not reads. On a large table, create them first with
-- CREATE INDEX CONCURRENTLY as described in docs/runbooks/market-data.md.
--
-- Everything is one transaction, so an interrupted upgrade leaves a schema the previous version can use.
SET LOCAL lock_timeout = '30s';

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

-- Move the constraints onto those indexes. These statements only change the catalog.

ALTER TABLE market_data.direct_event_journal
  DROP CONSTRAINT direct_event_journal_event_id_fkey,
  DROP CONSTRAINT direct_event_journal_event_id_key;

ALTER TABLE market_data.consumed_events DROP CONSTRAINT consumed_events_pkey;
ALTER TABLE market_data.consumed_events
  ADD CONSTRAINT consumed_events_pkey PRIMARY KEY USING INDEX consumed_events_identity_idx;
ALTER TABLE market_data.consumed_events
  DROP CONSTRAINT consumed_events_topic_partition_id_offset_id_key;

-- Rows journaled earlier have no occurred_at and expire through journal retention. Every new row
-- must have one, because a foreign key ignores rows with a missing column.
ALTER TABLE market_data.direct_event_journal
  ADD CONSTRAINT direct_event_journal_occurred_at_present
    CHECK (occurred_at IS NOT NULL) NOT VALID,
  ADD CONSTRAINT direct_event_journal_identity_fkey
    FOREIGN KEY (occurred_at, event_id)
    REFERENCES market_data.consumed_events (occurred_at, event_id)
    ON DELETE CASCADE NOT VALID;

-- The new symbol and time indexes also cover the reads these two served.
ALTER TABLE market_data.quotes DROP CONSTRAINT quotes_pkey;
DROP INDEX market_data.quotes_symbol_observed_idx;
ALTER TABLE market_data.bars DROP CONSTRAINT bars_pkey;
DROP INDEX market_data.bars_symbol_window_idx;
