-- The refresh of the last day: its partition is rebuilt with 10,000 late events and written
-- over the old file, through tierstore and then in dataset/. The write through tierstore is a
-- plain PUT of a key that exists, which tierstore refuses today (komira-ai/tierstore#599).
SET autoinstall_known_extensions = false;
SET threads = 1;
CREATE TABLE rebuilt AS
FROM read_parquet('dataset/*/*.parquet', hive_partitioning = true)
WHERE day = DATE '2026-10-08'
UNION ALL BY NAME
SELECT i AS event_id,
       DATE '2026-10-08' AS day,
       'region-' || (i % 5) AS region,
       'product-late' AS product,
       i % 1000 AS user_id,
       CAST(5 AS DECIMAL(10, 2)) AS amount
FROM range(400000, 410000) AS t(i);
COPY rebuilt TO 's3://examples/events'
  (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000, OVERWRITE_OR_IGNORE);
COPY rebuilt TO 'dataset'
  (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000, OVERWRITE_OR_IGNORE);
