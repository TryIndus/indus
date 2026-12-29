-- Events written directly to PostgreSQL have no Kafka position, and must be recordable when the
-- database refuses them. Without a position, the event ID keeps a retry from recording one twice.
ALTER TABLE market_data.rejected_events
  ALTER COLUMN partition_id DROP NOT NULL,
  ALTER COLUMN offset_id DROP NOT NULL;

CREATE UNIQUE INDEX rejected_events_direct_idx
  ON market_data.rejected_events (event_id)
  WHERE offset_id IS NULL;
