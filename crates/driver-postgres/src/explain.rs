//! `EXPLAIN (FORMAT JSON)` and `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` execution helper.

use queryn_core::{ExplainPlan, QuerynError, Result, parse_explain_json};

use crate::{PgConnection, format_pg_error};

impl PgConnection {
    /// Run `EXPLAIN (FORMAT JSON)` or `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` on `sql`
    /// and parse the resulting PostgreSQL plan tree.
    pub async fn explain_query(&self, sql: &str, analyze: bool) -> Result<ExplainPlan> {
        let trimmed = sql.trim().trim_end_matches(';');
        if trimmed.is_empty() {
            return Err(QuerynError::Query("Cannot EXPLAIN an empty query.".into()));
        }

        let explain_sql = if analyze {
            format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {trimmed}")
        } else {
            format!("EXPLAIN (FORMAT JSON) {trimmed}")
        };

        let row = self
            .client()
            .query_one(&explain_sql, &[])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        let raw_json: serde_json::Value = row
            .try_get(0)
            .map_err(|e| QuerynError::Query(format!("failed to read EXPLAIN JSON: {e}")))?;
        parse_explain_json(&raw_json.to_string())
    }
}
