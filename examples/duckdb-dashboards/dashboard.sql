-- The settings of a dashboard process that reads the dataset through tierstore. DuckDB's own
-- cache of remote files is off (it is on by default and lasts as long as the process), so every
-- read a query makes is a request to tierstore; its caches of HTTP and Parquet metadata are off
-- by default. Four threads, whatever the machine has.
SET autoinstall_known_extensions = false;
SET enable_external_file_cache = false;
SET threads = 4;
SET VARIABLE events = 's3://examples/events/*/*.parquet';
