//! [`queryn_core::Driver`] and [`queryn_core::DbConnection`] implementations for PostgreSQL.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use queryn_core::{
    CancelHandle, Capabilities, ColumnMeta, ConnectionConfig, ConstraintMeta, DbConnection,
    DbObjectInfo, Driver, DriverDialect, DriverKind, ErdGraph, ExplainPlan, FallbackDumpReport,
    IndexMeta, ObjectKind, QueryEvent, QuerynError, Result, SchemaInfo, SecretPassword,
    SqlDialectKind, SslMode, StagedMutation,
};
use tokio::sync::mpsc;
use tokio_postgres::{CancelToken, NoTls};

use crate::{PgConnection, ddl, format_pg_error, mutate, tls};

/// PostgreSQL driver factory implementing [`queryn_core::Driver`].
#[derive(Debug, Default, Clone, Copy)]
pub struct PostgresDriver;

#[async_trait]
impl Driver for PostgresDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Postgres
    }

    fn display_name(&self) -> &'static str {
        "PostgreSQL"
    }

    fn default_port(&self) -> Option<u16> {
        Some(5432)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::postgres()
    }

    fn dialect(&self) -> DriverDialect {
        DriverDialect::postgres()
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
    ) -> Result<Arc<dyn DbConnection>> {
        let conn = crate::connect(cfg, password).await?;
        Ok(Arc::new(conn))
    }

    async fn test_connection(
        &self,
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
    ) -> Result<String> {
        crate::test_connection(cfg, password).await
    }
}

/// Lock-free PostgreSQL query cancel handle backed by `tokio_postgres::CancelToken`.
struct PgCancelHandle {
    config: ConnectionConfig,
    token: CancelToken,
}

#[async_trait]
impl CancelHandle for PgCancelHandle {
    async fn cancel(&self) -> Result<()> {
        match self.config.ssl_mode {
            SslMode::Disable => self
                .token
                .cancel_query(NoTls)
                .await
                .map_err(|e| QuerynError::Connection(format!("cancel failed: {}", format_pg_error(&e)))),
            SslMode::Prefer | SslMode::Require => {
                let tls_conn = tls::make_rustls_connect(&self.config)?;
                self.token
                    .cancel_query(tls_conn)
                    .await
                    .map_err(|e| QuerynError::Connection(format!("cancel failed: {}", format_pg_error(&e))))
            }
        }
    }
}

#[async_trait]
impl DbConnection for PgConnection {
    fn driver_kind(&self) -> DriverKind {
        DriverKind::Postgres
    }

    fn config(&self) -> &ConnectionConfig {
        PgConnection::config(self)
    }

    fn database_name(&self) -> &str {
        PgConnection::database_name(self)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::postgres()
    }

    fn dialect(&self) -> DriverDialect {
        DriverDialect::postgres()
    }

    fn sql_dialect_kind(&self) -> SqlDialectKind {
        SqlDialectKind::PostgreSql
    }

    async fn ping(&self) -> Result<()> {
        PgConnection::ping(self).await
    }

    async fn server_version(&self) -> Result<String> {
        let row = self
            .client()
            .query_one("SELECT version()", &[])
            .await
            .map_err(|e| QuerynError::Connection(format_pg_error(&e)))?;
        Ok(row.get(0))
    }

    async fn connect_database(&self, database: &str) -> Result<Arc<dyn DbConnection>> {
        let conn = PgConnection::connect_database(self, database).await?;
        Ok(Arc::new(conn))
    }

    fn cancel_handle(&self) -> Option<Arc<dyn CancelHandle>> {
        Some(Arc::new(PgCancelHandle {
            config: self.config().clone(),
            token: self.cancel_token(),
        }))
    }

    fn execute_streaming(
        self: Arc<Self>,
        sql: String,
        row_limit: usize,
    ) -> mpsc::Receiver<QueryEvent> {
        PgConnection::execute_streaming(&self, sql, row_limit)
    }

    async fn execute_batch(&self, sql: &str) -> Result<()> {
        self.client()
            .batch_execute(sql)
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))
    }

    async fn execute_ddl_script(&self, statements: &[String]) -> Result<()> {
        PgConnection::execute_ddl_script(self, statements).await
    }

    async fn commit_staged_mutations(&self, mutations: &[StagedMutation]) -> Result<u64> {
        let n = PgConnection::commit_staged_mutations(self, mutations).await?;
        Ok(n as u64)
    }

    fn preview_staged_mutations(&self, mutations: &[StagedMutation]) -> String {
        mutate::preview_transaction_sql(mutations)
    }

    async fn explain_query(&self, sql: &str, analyze: bool) -> Result<ExplainPlan> {
        PgConnection::explain_query(self, sql, analyze).await
    }

    fn is_ddl_statement(&self, sql: &str) -> bool {
        ddl::is_ddl_statement(sql)
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        PgConnection::list_databases(self).await
    }

    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>> {
        PgConnection::list_schemas(self).await
    }

    async fn list_objects(&self, schema: &str, kind: ObjectKind) -> Result<Vec<DbObjectInfo>> {
        PgConnection::list_objects(self, schema, kind).await
    }

    async fn list_columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnMeta>> {
        PgConnection::list_columns(self, schema, table).await
    }

    async fn list_indexes(&self, schema: &str, table: &str) -> Result<Vec<IndexMeta>> {
        PgConnection::list_indexes(self, schema, table).await
    }

    async fn list_constraints(&self, schema: &str, table: &str) -> Result<Vec<ConstraintMeta>> {
        PgConnection::list_constraints(self, schema, table).await
    }

    async fn build_erd_graph(
        &self,
        schema: &str,
        focus_table: Option<&str>,
    ) -> Result<ErdGraph> {
        PgConnection::introspect_erd(self, schema, focus_table).await
    }

    async fn list_dependents(
        &self,
        schema: &str,
        object_name: Option<&str>,
    ) -> Result<Vec<String>> {
        PgConnection::list_dependents(self, schema, object_name).await
    }

    async fn get_object_ddl(&self, kind: &str, schema: &str, name: &str) -> Result<String> {
        PgConnection::get_object_ddl(self, kind, schema, name).await
    }

    async fn export_query_to_csv(&self, sql: &str, path: &Path) -> Result<usize> {
        PgConnection::export_query_to_csv(self, sql, path).await
    }

    async fn export_query_to_json(&self, sql: &str, path: &Path) -> Result<usize> {
        PgConnection::export_query_to_json(self, sql, path).await
    }

    async fn export_database_tables(
        &self,
        database: &str,
        dest_dir: &Path,
        as_json: bool,
    ) -> Result<(usize, u64)> {
        PgConnection::export_database_tables(self, database, dest_dir, as_json).await
    }

    async fn backup_database(
        &self,
        database: &str,
        dest_path: &Path,
        tool_bin_dir: Option<&str>,
    ) -> Result<Option<FallbackDumpReport>> {
        PgConnection::backup_database(self, database, dest_path, tool_bin_dir).await
    }

    async fn restore_database(
        &self,
        database: &str,
        src_path: &Path,
        tool_bin_dir: Option<&str>,
    ) -> Result<()> {
        PgConnection::restore_database(self, database, src_path, tool_bin_dir).await
    }
}
