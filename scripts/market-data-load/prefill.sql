-- Stores events first..last of :total as if the service had received them earlier, at 5,000 a second
-- ending an hour ago. Event IDs are as random as the real ones. One transaction keeps now(), and so
-- each event's time, the same in every table; foreign key checks are skipped only to save time.
SET session_replication_role = replica;
SET synchronous_commit = off;

BEGIN;
CREATE TEMP VIEW batch AS
SELECT i,
       md5('prefill-' || i)::uuid AS event_id,
       date_trunc('second', now()) - interval '1 hour'
         - (:total - i) * interval '200 microseconds' AS occurred_at,
       (string_to_array(:'symbols', ','))[1 + i % array_length(string_to_array(:'symbols', ','), 1)] AS symbol
FROM generate_series(:first::bigint, :last::bigint) AS i;

INSERT INTO market_data.consumed_events (event_id, topic, partition_id, offset_id, occurred_at)
SELECT event_id, 'market.quotes.v1',
       CASE WHEN :'transport' = 'kafka' THEN -1 END,
       CASE WHEN :'transport' = 'kafka' THEN i END,
       occurred_at
FROM batch;

INSERT INTO market_data.quotes
  (event_id, symbol, asset_class, observed_at, bid_price, ask_price, bid_size, ask_size,
   conditions, tape, provider_sequence, occurred_at)
SELECT event_id, symbol, CASE WHEN symbol LIKE '%/%' THEN 'crypto' ELSE 'equity' END, occurred_at,
       100 + (i % 10000) / 100.0, 100.01 + (i % 10000) / 100.0, 1 + i % 50, 1 + i % 40,
       '{R}', 'C', i, occurred_at
FROM batch;

INSERT INTO market_data.direct_event_journal (event_id, occurred_at, topic, payload)
SELECT event_id, occurred_at, 'market.quotes.v1', convert_to(repeat(md5(i::text), 10), 'UTF8')
FROM batch
WHERE :'transport' = 'postgres';
COMMIT;
