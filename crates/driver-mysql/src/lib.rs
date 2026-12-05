//! MySQL and MariaDB async driver for Queryn backed by `mysql_async` (rustls + ring).
//!
//! Automatically detects MySQL vs MariaDB from `SELECT VERSION()`, supports shared OpenSSH
//! tunnels and custom SSL CA/client certificates, `KILL QUERY` cancellation via a second
//! connection, session-level `READ ONLY` mode, lossless type decoding, and streaming export.

pub mod introspect;
pub mod mutate;
pub mod types;

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use mysql_async::prelude::Queryable as _;
use mysql_async::{ClientIdentity, Conn, OptsBuilder, SslOpts};
use queryn_core::{
    CancelHandle, Capabilities, CellValue, ColumnInfo, ColumnMeta, ConnectionConfig,
    ConstraintMeta, DbConnection, DbObjectInfo, Driver, DriverDialect, DriverKind, ErdGraph,
    ExplainPlan, FallbackDumpReport, IndexMeta, ObjectKind, PlanNode, QueryEvent, QuerySummary,
    QuerynError, Result, SchemaInfo, SecretPassword, SqlDialectKind, SshTunnelGuard, SslMode,
    StagedMutation,
};
use sqlparser::ast::Statement;
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use tokio::sync::{Mutex, mpsc};

use crate::types::{column_type_name, row_to_cells};

const STREAM_BATCH_SIZE: usize = 200;

/// Detected server flavor from `SELECT VERSION()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MySqlFlavor {
    MySql,
    MariaDb,
}

impl MySqlFlavor {
    pub fn detect(version_str: &str) -> Self {
        if version_str.to_ascii_lowercase().contains("mariadb") {
            Self::MariaDb
        } else {
            Self::MySql
        }
    }
}

/// MySQL / MariaDB driver factory implementing [`queryn_core::Driver`].
#[derive(Debug, Default, Clone, Copy)]
pub struct MySqlDriver;

#[async_trait]
impl Driver for MySqlDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::MySql
    }

    fn display_name(&self) -> &'static str {
        "MySQL / MariaDB"
    }

    fn default_port(&self) -> Option<u16> {
        Some(3306)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::mysql(true)
    }

    fn dialect(&self) -> DriverDialect {
        DriverDialect::mysql()
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
    ) -> Result<Arc<dyn DbConnection>> {
        let conn = MySqlConnection::connect(cfg, password).await?;
        Ok(Arc::new(conn))
    }

    async fn test_connection(
        &self,
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
    ) -> Result<String> {
        let conn = MySqlConnection::connect(cfg, password).await?;
        conn.server_version().await
    }
}

/// Lock-free MySQL/MariaDB query cancel handle that opens a lightweight second connection
/// and executes `KILL QUERY <connection_id>`.
struct MySqlCancelHandle {
    opts: OptsBuilder,
    connection_id: u32,
}

#[async_trait]
impl CancelHandle for MySqlCancelHandle {
    async fn cancel(&self) -> Result<()> {
        let mut kill_conn = Conn::new(self.opts.clone())
            .await
            .map_err(|e| QuerynError::Connection(format!("cancel connection failed: {e}")))?;
        let sql = format!("KILL QUERY {}", self.connection_id);
        let res = kill_conn.query_drop(&sql).await;
        let _ = kill_conn.disconnect().await;
        res.map_err(|e| QuerynError::Query(format!("KILL QUERY failed: {e}")))
    }
}

/// An active MySQL / MariaDB connection.
pub struct MySqlConnection {
    config: ConnectionConfig,
    password: Option<SecretPassword>,
    effective_opts: OptsBuilder,
    flavor: MySqlFlavor,
    version: String,
    connection_id: u32,
    conn: Arc<Mutex<Conn>>,
    _ssh_tunnel: Option<Arc<SshTunnelGuard>>,
}

fn build_opts(
    cfg: &ConnectionConfig,
    password: Option<&SecretPassword>,
    tunnel: Option<&SshTunnelGuard>,
) -> OptsBuilder {
    let host = if tunnel.is_some() {
        "127.0.0.1".to_string()
    } else {
        cfg.host.clone()
    };
    let port = tunnel.map(|t| t.local_port()).unwrap_or(cfg.port);

    let mut builder = OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(port)
        .user(Some(cfg.username.clone()));

    if let Some(pw) = password
        && !pw.is_empty()
    {
        builder = builder.pass(Some(pw.expose().to_string()));
    }
    let db = cfg.database.trim();
    if !db.is_empty() {
        builder = builder.db_name(Some(db.to_string()));
    }

    match cfg.ssl_mode {
        SslMode::Disable => {
            builder = builder.ssl_opts(None::<SslOpts>);
        }
        SslMode::Prefer | SslMode::Require => {
            let mut ssl = SslOpts::default();
            if let Some(ca) = cfg
                .ssl_root_cert
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ssl = ssl.with_root_certs(vec![PathBuf::from(ca).into()]);
            }
            if let (Some(cert), Some(key)) = (
                cfg.ssl_client_cert
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                cfg.ssl_client_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                ssl = ssl.with_client_identity(Some(ClientIdentity::new(
                    PathBuf::from(cert).into(),
                    PathBuf::from(key).into(),
                )));
            }
            builder = builder.ssl_opts(Some(ssl));
        }
    }

    builder
}

impl MySqlConnection {
    pub async fn connect(
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
    ) -> Result<Self> {
        cfg.validate()?;
        let tunnel = if let Some(ssh) = cfg.ssh_tunnel.as_ref().filter(|s| s.enabled) {
            Some(Arc::new(
                SshTunnelGuard::start(ssh, &cfg.host, cfg.port).await?,
            ))
        } else {
            None
        };
        Self::connect_with_existing_tunnel(cfg, password, tunnel).await
    }

    async fn connect_with_existing_tunnel(
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
        tunnel: Option<Arc<SshTunnelGuard>>,
    ) -> Result<Self> {
        cfg.validate()?;
        let opts = build_opts(cfg, password, tunnel.as_deref());
        let mut conn = match Conn::new(opts.clone()).await {
            Ok(c) => c,
            Err(err) if cfg.ssl_mode == SslMode::Prefer => {
                // Only fall back to plaintext if TLS itself was rejected by the server.
                let msg = err.to_string().to_ascii_lowercase();
                if msg.contains("ssl") || msg.contains("tls") {
                    let plain_opts = opts.clone().ssl_opts(None::<SslOpts>);
                    Conn::new(plain_opts)
                        .await
                        .map_err(|e| QuerynError::Connection(e.to_string()))?
                } else {
                    return Err(QuerynError::Connection(err.to_string()));
                }
            }
            Err(err) => return Err(QuerynError::Connection(err.to_string())),
        };

        let connection_id = conn.id();
        let version: String = conn
            .query_first("SELECT VERSION()")
            .await
            .map_err(|e| QuerynError::Connection(format!("SELECT VERSION() failed: {e}")))?
            .unwrap_or_else(|| "MySQL".into());
        let flavor = MySqlFlavor::detect(&version);

        if cfg.read_only {
            let _ = conn.query_drop("SET SESSION TRANSACTION READ ONLY").await;
        }

        Ok(Self {
            config: cfg.clone(),
            password: password.cloned(),
            effective_opts: opts,
            flavor,
            version,
            connection_id,
            conn: Arc::new(Mutex::new(conn)),
            _ssh_tunnel: tunnel,
        })
    }

    pub fn flavor(&self) -> MySqlFlavor {
        self.flavor
    }
}

#[async_trait]
impl DbConnection for MySqlConnection {
    fn driver_kind(&self) -> DriverKind {
        DriverKind::MySql
    }

    fn config(&self) -> &ConnectionConfig {
        &self.config
    }

    fn database_name(&self) -> &str {
        self.config.effective_database()
    }

    fn capabilities(&self) -> Capabilities {
        // MySQL 8.x supports EXPLAIN ANALYZE (text/tree); MariaDB supports ANALYZE FORMAT=JSON.
        let supports_analyze = self.flavor == MySqlFlavor::MariaDb;
        Capabilities::mysql(supports_analyze)
    }

    fn dialect(&self) -> DriverDialect {
        DriverDialect::mysql()
    }

    fn sql_dialect_kind(&self) -> SqlDialectKind {
        SqlDialectKind::MySql
    }

    async fn ping(&self) -> Result<()> {
        let mut guard = self.conn.lock().await;
        guard
            .ping()
            .await
            .map_err(|e| QuerynError::Connection(format!("MySQL ping failed: {e}")))
    }

    async fn server_version(&self) -> Result<String> {
        let prefix = match self.flavor {
            MySqlFlavor::MariaDb => "MariaDB",
            MySqlFlavor::MySql => "MySQL",
        };
        Ok(format!("{prefix} {}", self.version))
    }

    async fn connect_database(&self, database: &str) -> Result<Arc<dyn DbConnection>> {
        let db_cfg = self.config.with_database(database);
        let next = Self::connect_with_existing_tunnel(
            &db_cfg,
            self.password.as_ref(),
            self._ssh_tunnel.clone(),
        )
        .await?;
        Ok(Arc::new(next))
    }

    fn cancel_handle(&self) -> Option<Arc<dyn CancelHandle>> {
        Some(Arc::new(MySqlCancelHandle {
            opts: self.effective_opts.clone(),
            connection_id: self.connection_id,
        }))
    }

    fn execute_streaming(
        self: Arc<Self>,
        sql: String,
        row_limit: usize,
    ) -> mpsc::Receiver<QueryEvent> {
        let (tx, rx) = mpsc::channel(32);
        let conn_arc = self.conn.clone();

        tokio::spawn(async move {
            let started = Instant::now();
            let mut guard = conn_arc.lock().await;

            let mut result = match guard.query_iter(&sql).await {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(QueryEvent::Error(e.to_string())).await;
                    return;
                }
            };

            let cols: Vec<ColumnInfo> = result
                .columns_ref()
                .iter()
                .map(|c| ColumnInfo {
                    name: c.name_str().into_owned(),
                    type_name: column_type_name(c),
                })
                .collect();

            if cols.is_empty() {
                let affected = result.affected_rows();
                let _ = result.drop_result().await;
                let _ = tx
                    .send(QueryEvent::Completed(QuerySummary {
                        rows_loaded: 0,
                        rows_affected: Some(affected),
                        has_more: false,
                        duration: started.elapsed(),
                        command_tag: Some(format!("OK ({affected} row(s) affected)")),
                    }))
                    .await;
                return;
            }

            if tx.send(QueryEvent::Columns(cols)).await.is_err() {
                let _ = result.drop_result().await;
                return;
            }

            let mut batch: Vec<Vec<CellValue>> = Vec::with_capacity(STREAM_BATCH_SIZE);
            let mut total_loaded = 0usize;
            let mut has_more = false;

            loop {
                match result.next().await {
                    Ok(Some(row)) => {
                        if total_loaded >= row_limit {
                            has_more = true;
                            let _ = result.drop_result().await;
                            break;
                        }
                        batch.push(row_to_cells(&row));
                        total_loaded += 1;
                        if batch.len() >= STREAM_BATCH_SIZE {
                            let to_send = std::mem::replace(
                                &mut batch,
                                Vec::with_capacity(STREAM_BATCH_SIZE),
                            );
                            if tx.send(QueryEvent::Rows(to_send)).await.is_err() {
                                let _ = result.drop_result().await;
                                return;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx.send(QueryEvent::Error(e.to_string())).await;
                        return;
                    }
                }
            }

            if !batch.is_empty() && tx.send(QueryEvent::Rows(batch)).await.is_err() {
                return;
            }

            let _ = tx
                .send(QueryEvent::Completed(QuerySummary {
                    rows_loaded: total_loaded,
                    rows_affected: None,
                    has_more,
                    duration: started.elapsed(),
                    command_tag: None,
                }))
                .await;
        });

        rx
    }

    async fn execute_batch(&self, sql: &str) -> Result<()> {
        let mut guard = self.conn.lock().await;
        guard
            .query_drop(sql)
            .await
            .map_err(|e| QuerynError::Query(e.to_string()))
    }

    async fn execute_ddl_script(&self, statements: &[String]) -> Result<()> {
        // MySQL/MariaDB DDL causes implicit commits; execute statements sequentially.
        let mut guard = self.conn.lock().await;
        for stmt in statements {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            guard
                .query_drop(trimmed)
                .await
                .map_err(|e| QuerynError::Query(e.to_string()))?;
        }
        Ok(())
    }

    async fn commit_staged_mutations(&self, mutations: &[StagedMutation]) -> Result<u64> {
        let mut guard = self.conn.lock().await;
        mutate::commit_staged_mutations(&mut guard, mutations).await
    }

    fn preview_staged_mutations(&self, mutations: &[StagedMutation]) -> String {
        mutate::preview_transaction_sql(mutations)
    }

    async fn explain_query(&self, sql: &str, analyze: bool) -> Result<ExplainPlan> {
        let trimmed = sql.trim().trim_end_matches(';');
        let explain_sql = if analyze && self.flavor == MySqlFlavor::MariaDb {
            format!("ANALYZE FORMAT=JSON {trimmed}")
        } else {
            format!("EXPLAIN FORMAT=JSON {trimmed}")
        };

        let mut guard = self.conn.lock().await;
        let json_text: String = guard
            .query_first(&explain_sql)
            .await
            .map_err(|e| QuerynError::Query(format!("EXPLAIN failed: {e}")))?
            .ok_or_else(|| QuerynError::Query("EXPLAIN returned no output".into()))?;

        Ok(parse_mysql_explain_json(&json_text))
    }

    fn is_ddl_statement(&self, sql: &str) -> bool {
        let dialect = MySqlDialect {};
        let Ok(stmts) = Parser::parse_sql(&dialect, sql) else {
            let upper = sql.trim_start().to_ascii_uppercase();
            return upper.starts_with("CREATE ")
                || upper.starts_with("ALTER ")
                || upper.starts_with("DROP ")
                || upper.starts_with("RENAME TABLE");
        };
        stmts.iter().any(|stmt| {
            matches!(
                stmt,
                Statement::CreateTable(_)
                    | Statement::CreateView(_)
                    | Statement::CreateIndex(_)
                    | Statement::CreateDatabase { .. }
                    | Statement::CreateFunction(_)
                    | Statement::CreateTrigger(_)
                    | Statement::AlterTable(_)
                    | Statement::Drop { .. }
                    | Statement::DropFunction(_)
                    | Statement::DropTrigger(_)
            )
        })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let mut guard = self.conn.lock().await;
        introspect::list_databases(&mut guard).await
    }

    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>> {
        Ok(introspect::list_schemas_for_db(self.database_name()))
    }

    async fn list_objects(&self, schema: &str, kind: ObjectKind) -> Result<Vec<DbObjectInfo>> {
        let mut guard = self.conn.lock().await;
        introspect::list_objects(&mut guard, schema, kind).await
    }

    async fn list_columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnMeta>> {
        let mut guard = self.conn.lock().await;
        introspect::list_columns(&mut guard, schema, table).await
    }

    async fn list_indexes(&self, schema: &str, table: &str) -> Result<Vec<IndexMeta>> {
        let mut guard = self.conn.lock().await;
        introspect::list_indexes(&mut guard, schema, table).await
    }

    async fn list_constraints(&self, schema: &str, table: &str) -> Result<Vec<ConstraintMeta>> {
        let mut guard = self.conn.lock().await;
        introspect::list_constraints(&mut guard, schema, table).await
    }

    async fn build_erd_graph(&self, schema: &str, focus_table: Option<&str>) -> Result<ErdGraph> {
        let mut guard = self.conn.lock().await;
        introspect::build_erd_graph(&mut guard, schema, focus_table).await
    }

    async fn list_dependents(
        &self,
        _schema: &str,
        _object_name: Option<&str>,
    ) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn get_object_ddl(&self, kind: &str, schema: &str, name: &str) -> Result<String> {
        let mut guard = self.conn.lock().await;
        introspect::get_object_ddl(&mut guard, kind, schema, name).await
    }

    async fn export_query_to_csv(&self, sql: &str, path: &Path) -> Result<usize> {
        let mut guard = self.conn.lock().await;
        let mut result = guard
            .query_iter(sql)
            .await
            .map_err(|e| QuerynError::Query(e.to_string()))?;

        let col_names: Vec<String> = result
            .columns_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();
        let file = File::create(path)
            .map_err(|e| QuerynError::Storage(format!("create CSV failed: {e}")))?;
        let mut writer = csv::Writer::from_writer(BufWriter::new(file));
        writer
            .write_record(&col_names)
            .map_err(|e| QuerynError::Storage(format!("write CSV header failed: {e}")))?;

        let mut count = 0usize;
        while let Some(row) = result
            .next()
            .await
            .map_err(|e| QuerynError::Query(e.to_string()))?
        {
            let cells = row_to_cells(&row);
            let record: Vec<String> = cells
                .iter()
                .map(|c| {
                    if c.is_null() {
                        String::new()
                    } else {
                        c.display_text()
                    }
                })
                .collect();
            writer
                .write_record(&record)
                .map_err(|e| QuerynError::Storage(format!("write CSV row failed: {e}")))?;
            count += 1;
        }
        writer
            .flush()
            .map_err(|e| QuerynError::Storage(format!("flush CSV failed: {e}")))?;
        Ok(count)
    }

    async fn export_query_to_json(&self, sql: &str, path: &Path) -> Result<usize> {
        let mut guard = self.conn.lock().await;
        let mut result = guard
            .query_iter(sql)
            .await
            .map_err(|e| QuerynError::Query(e.to_string()))?;

        let col_names: Vec<String> = result
            .columns_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();
        let file = File::create(path)
            .map_err(|e| QuerynError::Storage(format!("create JSON failed: {e}")))?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(b"[\n")
            .map_err(|e| QuerynError::Storage(format!("write JSON failed: {e}")))?;

        let mut count = 0usize;
        while let Some(row) = result
            .next()
            .await
            .map_err(|e| QuerynError::Query(e.to_string()))?
        {
            let cells = row_to_cells(&row);
            let mut obj = serde_json::Map::with_capacity(col_names.len());
            for (name, cell) in col_names.iter().zip(cells.iter()) {
                obj.insert(name.clone(), cell.to_json_value());
            }
            if count > 0 {
                writer
                    .write_all(b",\n")
                    .map_err(|e| QuerynError::Storage(format!("write JSON failed: {e}")))?;
            }
            serde_json::to_writer(&mut writer, &serde_json::Value::Object(obj))
                .map_err(|e| QuerynError::Storage(format!("serialize JSON failed: {e}")))?;
            count += 1;
        }
        writer
            .write_all(b"\n]\n")
            .map_err(|e| QuerynError::Storage(format!("write JSON footer failed: {e}")))?;
        writer
            .flush()
            .map_err(|e| QuerynError::Storage(format!("flush JSON failed: {e}")))?;
        Ok(count)
    }

    async fn export_database_tables(
        &self,
        database: &str,
        dest_dir: &Path,
        as_json: bool,
    ) -> Result<(usize, u64)> {
        let tables = self.list_objects(database, ObjectKind::Table).await?;
        let d = DriverDialect::mysql();
        let ext = if as_json { "json" } else { "csv" };
        let mut table_count = 0usize;
        let mut total_rows = 0u64;

        for tbl in tables {
            let sql = format!("SELECT * FROM {}", d.quote_qualified(database, &tbl.name));
            let safe_tbl = tbl
                .name
                .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
            let file_path = dest_dir.join(format!("{database}.{safe_tbl}.{ext}"));
            let n = if as_json {
                self.export_query_to_json(&sql, &file_path).await?
            } else {
                self.export_query_to_csv(&sql, &file_path).await?
            };
            table_count += 1;
            total_rows += n as u64;
        }
        Ok((table_count, total_rows))
    }

    async fn backup_database(
        &self,
        database: &str,
        dest_path: &Path,
        _tool_bin_dir: Option<&str>,
    ) -> Result<Option<FallbackDumpReport>> {
        let tables = self.list_objects(database, ObjectKind::Table).await?;
        let d = DriverDialect::mysql();
        let file = File::create(dest_path)
            .map_err(|e| QuerynError::Storage(format!("create SQL dump failed: {e}")))?;
        let mut w = BufWriter::new(file);

        writeln!(w, "-- Queryn MySQL/MariaDB SQL Dump ({database})")
            .map_err(|e| QuerynError::Storage(format!("write header: {e}")))?;
        writeln!(w, "SET FOREIGN_KEY_CHECKS = 0;\n")
            .map_err(|e| QuerynError::Storage(format!("write header: {e}")))?;

        let mut total_rows = 0u64;
        for tbl in &tables {
            let ddl = self.get_object_ddl("table", database, &tbl.name).await?;
            writeln!(w, "{ddl}\n").map_err(|e| QuerynError::Storage(format!("write ddl: {e}")))?;

            let sql = format!("SELECT * FROM {}", d.quote_qualified(database, &tbl.name));
            let mut guard = self.conn.lock().await;
            let mut res = guard
                .query_iter(&sql)
                .await
                .map_err(|e| QuerynError::Query(e.to_string()))?;
            while let Some(row) = res
                .next()
                .await
                .map_err(|e| QuerynError::Query(e.to_string()))?
            {
                let cells = row_to_cells(&row);
                let vals: Vec<String> = cells
                    .iter()
                    .map(|c| match c {
                        CellValue::Null => "NULL".into(),
                        CellValue::Bool(b) => if *b { "1" } else { "0" }.into(),
                        CellValue::Int(i) => i.to_string(),
                        CellValue::Float(f) => f.to_string(),
                        CellValue::Numeric(s) => s.clone(),
                        CellValue::Bytes(b) => {
                            let mut s = String::with_capacity(b.len() * 2 + 2);
                            s.push_str("0x");
                            for byte in b {
                                use std::fmt::Write as _;
                                let _ = write!(&mut s, "{byte:02x}");
                            }
                            s
                        }
                        CellValue::Text(s) | CellValue::Json(s) | CellValue::Array(s) => {
                            d.quote_literal(s)
                        }
                    })
                    .collect();
                writeln!(
                    w,
                    "INSERT INTO {} VALUES ({});",
                    d.quote_qualified(database, &tbl.name),
                    vals.join(", ")
                )
                .map_err(|e| QuerynError::Storage(format!("write insert: {e}")))?;
                total_rows += 1;
            }
            writeln!(w).map_err(|e| QuerynError::Storage(format!("write nl: {e}")))?;
        }

        writeln!(w, "SET FOREIGN_KEY_CHECKS = 1;")
            .map_err(|e| QuerynError::Storage(format!("write footer: {e}")))?;
        w.flush()
            .map_err(|e| QuerynError::Storage(format!("flush dump: {e}")))?;

        Ok(Some(FallbackDumpReport {
            tables: tables.len(),
            rows: total_rows,
            sequences: 0,
            indexes: 0,
        }))
    }

    async fn restore_database(
        &self,
        _database: &str,
        src_path: &Path,
        _tool_bin_dir: Option<&str>,
    ) -> Result<()> {
        let sql = std::fs::read_to_string(src_path)
            .map_err(|e| QuerynError::Storage(format!("read SQL restore file failed: {e}")))?;
        let stmts: Vec<String> = queryn_core::split_statements(&sql)
            .into_iter()
            .map(|s| s.text)
            .collect();
        self.execute_ddl_script(&stmts).await
    }
}

/// Convert MySQL / MariaDB `EXPLAIN FORMAT=JSON` output into [`ExplainPlan`].
pub fn parse_mysql_explain_json(raw_json: &str) -> ExplainPlan {
    let parsed: serde_json::Value =
        serde_json::from_str(raw_json).unwrap_or(serde_json::Value::Null);
    let mut children = Vec::new();
    let total_cost = parsed
        .pointer("/query_block/cost_info/query_cost")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        });

    if let Some(qb) = parsed.get("query_block") {
        collect_mysql_plan_nodes(qb, &mut children);
    }

    let root = if children.len() == 1 {
        children.into_iter().next().unwrap()
    } else {
        PlanNode {
            node_type: "MySQL Query Block".into(),
            relation_name: None,
            schema: None,
            alias: None,
            index_name: None,
            startup_cost: None,
            total_cost,
            plan_rows: None,
            actual_rows: None,
            actual_total_time_ms: None,
            actual_loops: None,
            shared_hit_blocks: None,
            shared_read_blocks: None,
            filter: None,
            index_cond: None,
            children,
        }
    };

    ExplainPlan {
        root,
        planning_time_ms: None,
        execution_time_ms: None,
        raw_json: raw_json.to_string(),
    }
}

fn collect_mysql_plan_nodes(val: &serde_json::Value, out: &mut Vec<PlanNode>) {
    if let Some(tbl) = val.get("table") {
        let access = tbl
            .get("access_type")
            .and_then(|v| v.as_str())
            .unwrap_or("scan");
        let node_type = if access.eq_ignore_ascii_case("ALL") {
            "Seq Scan".to_string()
        } else {
            format!("Table Access ({access})")
        };
        let table_name = tbl
            .get("table_name")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let key = tbl.get("key").and_then(|v| v.as_str()).map(str::to_string);
        let rows = tbl
            .get("rows_examined_per_scan")
            .or_else(|| tbl.get("rows"))
            .and_then(|v| v.as_f64());
        let actual_rows = tbl.get("r_rows").and_then(|v| v.as_f64());
        let actual_time = tbl.get("r_total_time_ms").and_then(|v| v.as_f64());
        let filter = tbl
            .get("attached_condition")
            .and_then(|v| v.as_str())
            .map(str::to_string);

        out.push(PlanNode {
            node_type,
            relation_name: table_name,
            schema: None,
            alias: None,
            index_name: key,
            startup_cost: None,
            total_cost: tbl.pointer("/cost_info/read_cost").and_then(|v| {
                v.as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .or_else(|| v.as_f64())
            }),
            plan_rows: rows,
            actual_rows,
            actual_total_time_ms: actual_time,
            actual_loops: None,
            shared_hit_blocks: None,
            shared_read_blocks: None,
            filter,
            index_cond: None,
            children: Vec::new(),
        });
    }
    if let Some(nl) = val.get("nested_loop").and_then(|v| v.as_array()) {
        for item in nl {
            collect_mysql_plan_nodes(item, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_mysql_vs_mariadb_flavor() {
        assert_eq!(MySqlFlavor::detect("8.4.3"), MySqlFlavor::MySql);
        assert_eq!(
            MySqlFlavor::detect("11.4.4-MariaDB-ubu2404"),
            MySqlFlavor::MariaDb
        );
    }

    #[test]
    fn parses_mysql_explain_json_all_scan_as_seq_scan() {
        let json = r#"{
            "query_block": {
                "select_id": 1,
                "cost_info": { "query_cost": "12.50" },
                "table": {
                    "table_name": "users",
                    "access_type": "ALL",
                    "rows_examined_per_scan": 1000,
                    "attached_condition": "(`app`.`users`.`active` = 1)"
                }
            }
        }"#;
        let plan = parse_mysql_explain_json(json);
        assert!(plan.root.is_seq_scan());
        assert_eq!(plan.root.relation_name.as_deref(), Some("users"));
        assert_eq!(plan.root.plan_rows, Some(1000.0));
    }
}
