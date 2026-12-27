-- Make all indexes again, see MigrationService::rebuild_indexes.
--
-- When Treeline was stopped at a bad moment, DuckDB could forget to add the last
-- changes to an index. From then on a row can't be found by what's in that index: a
-- bank sync adds a transaction that's already there, and undoing a split leaves the
-- parts. Now opening the database makes sure that can't happen, but an index that has
-- something missing stays that way until it's made again. 015 was about the same.
SELECT 1;
