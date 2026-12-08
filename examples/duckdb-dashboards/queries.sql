-- The dashboard: five queries over the files that the variable `events` matches, with their
-- day partitions as a column. Every result has an order, and every sum is a DECIMAL, so that a
-- result is the same text on every run.
CREATE VIEW events AS FROM read_parquet(getvariable('events'), hive_partitioning = true);
SELECT day, count(*) AS events, sum(amount) AS revenue FROM events GROUP BY day ORDER BY day;
SELECT region, count(DISTINCT user_id) AS users FROM events GROUP BY region ORDER BY region;
SELECT product, sum(amount) AS revenue FROM events WHERE day >= DATE '2026-10-06'
GROUP BY product ORDER BY revenue DESC, product LIMIT 5;
SELECT region, CAST(avg(amount) AS DECIMAL(10, 2)) AS average FROM events
WHERE day = DATE '2026-10-08' GROUP BY region ORDER BY region;
SELECT count(*) AS big_orders FROM events WHERE amount > 99.5;
