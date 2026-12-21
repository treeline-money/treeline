-- Receipts for writes sent with an idempotency key (MCP query_write).
-- A retried call with the same key returns the stored result instead of
-- running the write again. Old receipts are pruned after 30 days.
CREATE TABLE IF NOT EXISTS sys_write_receipts (
    idempotency_key VARCHAR PRIMARY KEY,
    sql_hash VARCHAR NOT NULL,
    result VARCHAR NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT current_timestamp
);
