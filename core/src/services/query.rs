//! Query service - SQL query execution

use std::sync::Arc;

use anyhow::Result;

use crate::adapters::duckdb::{DuckDbRepository, QueryResult};

/// Query service for SQL execution
pub struct QueryService {
    repository: Arc<DuckDbRepository>,
}

impl QueryService {
    pub fn new(repository: Arc<DuckDbRepository>) -> Self {
        Self { repository }
    }

    /// Execute a read-only SQL query (SELECT only)
    pub fn execute(&self, sql: &str) -> Result<QueryResult> {
        self.repository.execute_query(sql)
    }

    /// Execute a read-only SQL query.
    ///
    /// Read-only is enforced in layers: statement-level classification from
    /// the parsed AST, a DuckDB READ_ONLY connection, and external filesystem
    /// access disabled on that connection. This is the authorization boundary
    /// for untrusted callers like the MCP `query` tool.
    pub fn execute_readonly(&self, sql: &str) -> Result<QueryResult> {
        self.repository.execute_query_readonly(sql)
    }

    /// Execute arbitrary SQL (read or write)
    ///
    /// For SELECT queries, returns columns and rows.
    /// For write queries (INSERT/UPDATE/DELETE), returns affected_rows count.
    pub fn execute_sql(&self, sql: &str) -> Result<QueryResult> {
        self.repository.execute_sql(sql)
    }

    /// How many rows a write would change, without changing anything.
    pub fn preview_write(&self, sql: &str) -> Result<QueryResult> {
        self.repository.preview_write(sql)
    }

    /// Execute a write at most once per idempotency key.
    /// Returns the result and whether it was replayed from an earlier call.
    pub fn execute_sql_idempotent(&self, sql: &str, key: &str) -> Result<(QueryResult, bool)> {
        self.repository.execute_sql_idempotent(sql, key)
    }

    /// Execute parameterized SQL (read or write)
    ///
    /// Parameters are passed as JSON values and bound to ? placeholders.
    pub fn execute_sql_with_params(
        &self,
        sql: &str,
        params: &[serde_json::Value],
    ) -> Result<QueryResult> {
        self.repository.execute_sql_with_params(sql, params)
    }
}
