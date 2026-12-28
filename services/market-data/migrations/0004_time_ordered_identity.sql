-- Moves the constraints onto the indexes built by 0003. Every statement only changes the catalog.
SET LOCAL lock_timeout = '30s';

ALTER TABLE market_data.direct_event_journal
  DROP CONSTRAINT direct_event_journal_event_id_fkey,
  DROP CONSTRAINT direct_event_journal_event_id_key;

ALTER TABLE market_data.consumed_events DROP CONSTRAINT consumed_events_pkey;
ALTER TABLE market_data.consumed_events
  ADD CONSTRAINT consumed_events_pkey PRIMARY KEY USING INDEX consumed_events_identity_idx;
ALTER TABLE market_data.consumed_events
  DROP CONSTRAINT consumed_events_topic_partition_id_offset_id_key;

-- Rows journaled before 0003 have no occurred_at and expire through journal retention. Every new row
-- must have one, because a foreign key ignores rows with a missing column.
ALTER TABLE market_data.direct_event_journal
  ADD CONSTRAINT direct_event_journal_occurred_at_present
    CHECK (occurred_at IS NOT NULL) NOT VALID,
  ADD CONSTRAINT direct_event_journal_identity_fkey
    FOREIGN KEY (occurred_at, event_id)
    REFERENCES market_data.consumed_events (occurred_at, event_id)
    ON DELETE CASCADE NOT VALID;

-- The symbol and time indexes from 0003 also cover the reads these two served.
ALTER TABLE market_data.quotes DROP CONSTRAINT quotes_pkey;
DROP INDEX market_data.quotes_symbol_observed_idx;
ALTER TABLE market_data.bars DROP CONSTRAINT bars_pkey;
DROP INDEX market_data.bars_symbol_window_idx;
