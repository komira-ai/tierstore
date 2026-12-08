-- The dataset: 400,000 sales events over eight days, written twice as Parquet partitioned by
-- day (one file a day, row groups of 10,000 rows): to dataset/ in the work directory, the copy
-- the local run reads, and through tierstore to s3://examples/events/. One thread, so that the
-- files are the same bytes on every machine; every value is a function of the row number.
SET autoinstall_known_extensions = false;
SET threads = 1;
CREATE TABLE events AS
SELECT i AS event_id,
       DATE '2026-10-01' + CAST(i % 8 AS INTEGER) AS day,
       'region-' || (i % 5) AS region,
       'product-' || lpad(CAST((i * 7) % 40 AS VARCHAR), 2, '0') AS product,
       (i * 37) % 1000 AS user_id,
       CAST(((i * 13) % 10000) / 100 AS DECIMAL(10, 2)) AS amount
FROM range(400000) AS t(i);
COPY events TO 'dataset' (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000);
COPY events TO 's3://examples/events' (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000);
