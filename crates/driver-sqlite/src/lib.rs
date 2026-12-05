//! SQLite database driver for Queryn backed by bundled `rusqlite`.
//!
//! All synchronous SQLite operations execute on Tokio's blocking pool (`spawn_blocking`)
//! guarded by a per-connection `Mutex<rusqlite::Connection>`, while query cancellation uses
//! SQLite's lock-free `rusqlite::InterruptHandle`.

pub mod dump;
pub mod introspect;
pub mod mutate;
pub mod types;

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use queryn_core::{
    CancelHandle, Capabilities, CellValue, ColumnInfo, ColumnMeta, ConnectionConfig,
    ConstraintMeta, DbConnection, DbObjectInfo, Driver, DriverDialect, DriverKind, ErdGraph,
    ExplainPlan, FallbackDumpReport, IndexMeta, ObjectKind, PlanNode, QueryEvent, QuerySummary,
    QuerynError, Result, SchemaInfo, SecretPassword, SqlDialectKind, StagedMutation,
};
use rusqlite::{Connection, InterruptHandle, OpenFlags};
use sqlparser::ast::Statement;
use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;
use tokio::sync::mpsc;

use crate::types::value_ref_to_cell;

const STREAM_BATCH_SIZE: usize = 200;

/// SQLite driver factory implementing [`queryn_core::Driver`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SqliteDriver;

#[async_trait]
impl Driver for SqliteDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Sqlite
    }

    fn display_name(&self) -> &'static str {
        "SQLite"
    }

    fn default_port(&self) -> Option<u16> {
        None
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::sqlite()
    }

    fn dialect(&self) -> DriverDialect {
        DriverDialect::sqlite()
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _password: Option<&SecretPassword>,
    ) -> Result<Arc<dyn DbConnection>> {
        let conn = SqliteConnection::open(cfg.clone()).await?;
        Ok(Arc::new(conn))
    }

    async fn test_connection(
        &self,
        cfg: &ConnectionConfig,
        _password: Option<&SecretPassword>,
    ) -> Result<String> {
        let conn = SqliteConnection::open(cfg.clone()).await?;
        conn.server_version().await
    }
}

/// Lock-free SQLite query cancellation handle backed by [`rusqlite::InterruptHandle`].
pub struct SqliteCancelHandle {
    handle: Arc<InterruptHandle>,
}

#[async_trait]
impl CancelHandle for SqliteCancelHandle {
    async fn cancel(&self) -> Result<()> {
        self.handle.interrupt();
        Ok(())
    }
}

/// An active SQLite connection bridged to async Tokio via `spawn_blocking`.
pub struct SqliteConnection {
    config: ConnectionConfig,
    db_display_name: String,
    conn: Arc<Mutex<Connection>>,
    interrupt: Arc<InterruptHandle>,
}

impl SqliteConnection {
    /// Open a SQLite database file (or `:memory:`) according to `cfg`.
    pub async fn open(cfg: ConnectionConfig) -> Result<Self> {
        cfg.validate()?;
        let path_str = cfg
            .sqlite_path
            .clone()
            .ok_or_else(|| QuerynError::InvalidConfig("SQLite path is required".into()))?;
        let read_only = cfg.read_only;
        let create_if_missing = cfg.sqlite_create_if_missing;

        let db_display_name = if path_str.trim() == ":memory:" {
            ":memory:".to_string()
        } else {
            Path::new(&path_str)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| path_str.clone())
        };

        let path_for_open = path_str.clone();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection> {
            let trimmed = path_for_open.trim();
            let c = if trimmed == ":memory:" {
                Connection::open_in_memory()
                    .map_err(|e| QuerynError::Connection(format!("open in-memory SQLite: {e}")))?
            } else {
                let mut flags = if read_only {
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                } else if create_if_missing {
                    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
                } else {
                    OpenFlags::SQLITE_OPEN_READ_WRITE
                };
                flags |= OpenFlags::SQLITE_OPEN_NO_MUTEX;
                Connection::open_with_flags(trimmed, flags).map_err(|e| {
                    QuerynError::Connection(format!("failed to open SQLite '{trimmed}': {e}"))
                })?
            };

            let _ = c.busy_timeout(std::time::Duration::from_secs(5));
            let _ = c.execute_batch("PRAGMA foreign_keys = ON;");
            if read_only {
                let _ = c.execute_batch("PRAGMA query_only = ON;");
            }
            Ok(c)
        })
        .await
        .map_err(|e| QuerynError::Connection(format!("SQLite open task failed: {e}")))??;

        let interrupt = Arc::new(conn.get_interrupt_handle());
        Ok(Self {
            config: cfg,
            db_display_name,
            conn: Arc::new(Mutex::new(conn)),
            interrupt,
        })
    }

    async fn with_conn<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let arc = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = arc
                .lock()
                .map_err(|_| QuerynError::Connection("SQLite connection lock poisoned".into()))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| QuerynError::Query(format!("SQLite worker task failed: {e}")))?
    }
}

#[async_trait]
impl DbConnection for SqliteConnection {
    fn driver_kind(&self) -> DriverKind {
        DriverKind::Sqlite
    }

    fn config(&self) -> &ConnectionConfig {
        &self.config
    }

    fn database_name(&self) -> &str {
        &self.db_display_name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::sqlite()
    }

    fn dialect(&self) -> DriverDialect {
        DriverDialect::sqlite()
    }

    fn sql_dialect_kind(&self) -> SqlDialectKind {
        SqlDialectKind::Sqlite
    }

    async fn ping(&self) -> Result<()> {
        self.with_conn(|c| {
            c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                .map_err(|e| QuerynError::Connection(format!("SQLite ping failed: {e}")))?;
            Ok(())
        })
        .await
    }

    async fn server_version(&self) -> Result<String> {
        self.with_conn(|c| {
            let v: String = c
                .query_row("SELECT sqlite_version()", [], |r| r.get(0))
                .map_err(|e| QuerynError::Connection(format!("SQLite version failed: {e}")))?;
            Ok(format!("SQLite {v}"))
        })
        .await
    }

    async fn connect_database(&self, _database: &str) -> Result<Arc<dyn DbConnection>> {
        // SQLite has a single file connection; attached DBs are exposed as schemas.
        Ok(Arc::new(SqliteConnection {
            config: self.config.clone(),
            db_display_name: self.db_display_name.clone(),
            conn: self.conn.clone(),
            interrupt: self.interrupt.clone(),
        }))
    }

    fn cancel_handle(&self) -> Option<Arc<dyn CancelHandle>> {
        Some(Arc::new(SqliteCancelHandle {
            handle: self.interrupt.clone(),
        }))
    }

    fn execute_streaming(
        self: Arc<Self>,
        sql: String,
        row_limit: usize,
    ) -> mpsc::Receiver<QueryEvent> {
        let (tx, rx) = mpsc::channel(32);
        let conn_arc = self.conn.clone();

        tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let guard = match conn_arc.lock() {
                Ok(g) => g,
                Err(_) => {
                    let _ = tx
                        .blocking_send(QueryEvent::Error("SQLite connection lock poisoned".into()));
                    return;
                }
            };

            let mut stmt = match guard.prepare(&sql) {
                Ok(s) => s,
                Err(e) => {
                    let _ = tx.blocking_send(QueryEvent::Error(format_sqlite_error(&e)));
                    return;
                }
            };

            let col_count = stmt.column_count();
            if col_count == 0 {
                match stmt.execute([]) {
                    Ok(affected) => {
                        let _ = tx.blocking_send(QueryEvent::Completed(QuerySummary {
                            rows_loaded: 0,
                            rows_affected: Some(affected as u64),
                            has_more: false,
                            duration: started.elapsed(),
                            command_tag: Some(format!("OK ({affected} row(s) affected)")),
                        }));
                    }
                    Err(e) => {
                        let _ = tx.blocking_send(QueryEvent::Error(format_sqlite_error(&e)));
                    }
                }
                return;
            }

            let cols: Vec<ColumnInfo> = stmt
                .columns()
                .map(|c| ColumnInfo {
                    name: c.name().to_string(),
                    type_name: c.decl_type().unwrap_or("ANY").to_string(),
                })
                .collect();

            if tx.blocking_send(QueryEvent::Columns(cols)).is_err() {
                return;
            }

            let mut rows = match stmt.query([]) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.blocking_send(QueryEvent::Error(format_sqlite_error(&e)));
                    return;
                }
            };

            let mut batch: Vec<Vec<CellValue>> = Vec::with_capacity(STREAM_BATCH_SIZE);
            let mut total_loaded = 0usize;
            let mut has_more = false;

            loop {
                match rows.next() {
                    Ok(Some(row)) => {
                        if total_loaded >= row_limit {
                            has_more = true;
                            break;
                        }
                        let mut cells = Vec::with_capacity(col_count);
                        for i in 0..col_count {
                            let cell = match row.get_ref(i) {
                                Ok(v) => value_ref_to_cell(v),
                                Err(e) => CellValue::Text(format!("<decode error: {e}>")),
                            };
                            cells.push(cell);
                        }
                        batch.push(cells);
                        total_loaded += 1;

                        if batch.len() >= STREAM_BATCH_SIZE {
                            let to_send = std::mem::replace(
                                &mut batch,
                                Vec::with_capacity(STREAM_BATCH_SIZE),
                            );
                            if tx.blocking_send(QueryEvent::Rows(to_send)).is_err() {
                                return;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx.blocking_send(QueryEvent::Error(format_sqlite_error(&e)));
                        return;
                    }
                }
            }

            if !batch.is_empty() && tx.blocking_send(QueryEvent::Rows(batch)).is_err() {
                return;
            }

            let _ = tx.blocking_send(QueryEvent::Completed(QuerySummary {
                rows_loaded: total_loaded,
                rows_affected: None,
                has_more,
                duration: started.elapsed(),
                command_tag: None,
            }));
        });

        rx
    }

    async fn execute_batch(&self, sql: &str) -> Result<()> {
        let sql_owned = sql.to_string();
        self.with_conn(move |c| {
            c.execute_batch(&sql_owned)
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))
        })
        .await
    }

    async fn execute_ddl_script(&self, statements: &[String]) -> Result<()> {
        let non_empty: Vec<String> = statements
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if non_empty.is_empty() {
            return Ok(());
        }
        self.with_conn(move |c| {
            let tx = c
                .transaction()
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            for stmt in &non_empty {
                tx.execute_batch(stmt)
                    .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            }
            tx.commit()
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            Ok(())
        })
        .await
    }

    async fn commit_staged_mutations(&self, mutations: &[StagedMutation]) -> Result<u64> {
        let owned = mutations.to_vec();
        self.with_conn(move |c| mutate::commit_staged_mutations(c, &owned))
            .await
    }

    fn preview_staged_mutations(&self, mutations: &[StagedMutation]) -> String {
        mutate::preview_transaction_sql(mutations)
    }

    async fn explain_query(&self, sql: &str, _analyze: bool) -> Result<ExplainPlan> {
        let trimmed = sql.trim().trim_end_matches(';');
        let explain_sql = format!("EXPLAIN QUERY PLAN {trimmed}");
        self.with_conn(move |c| {
            let mut stmt = c
                .prepare(&explain_sql)
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            let rows: Vec<(i64, i64, String)> = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;

            let raw_text = rows
                .iter()
                .map(|(id, parent, detail)| format!("{id}|{parent}|{detail}"))
                .collect::<Vec<_>>()
                .join("\n");

            Ok(build_sqlite_explain_plan(&rows, raw_text))
        })
        .await
    }

    fn is_ddl_statement(&self, sql: &str) -> bool {
        let dialect = SQLiteDialect {};
        let Ok(stmts) = Parser::parse_sql(&dialect, sql) else {
            let upper = sql.trim_start().to_ascii_uppercase();
            return upper.starts_with("CREATE ")
                || upper.starts_with("ALTER ")
                || upper.starts_with("DROP ")
                || upper.starts_with("ATTACH ")
                || upper.starts_with("DETACH ");
        };
        stmts.iter().any(|stmt| {
            matches!(
                stmt,
                Statement::CreateTable(_)
                    | Statement::CreateView(_)
                    | Statement::CreateIndex(_)
                    | Statement::CreateTrigger(_)
                    | Statement::AlterTable(_)
                    | Statement::Drop { .. }
                    | Statement::DropTrigger(_)
            )
        })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(vec![self.db_display_name.clone()])
    }

    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>> {
        self.with_conn(|c| introspect::list_schemas(c)).await
    }

    async fn list_objects(&self, schema: &str, kind: ObjectKind) -> Result<Vec<DbObjectInfo>> {
        let s = schema.to_string();
        self.with_conn(move |c| introspect::list_objects(c, &s, kind))
            .await
    }

    async fn list_columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnMeta>> {
        let s = schema.to_string();
        let t = table.to_string();
        self.with_conn(move |c| introspect::list_columns(c, &s, &t))
            .await
    }

    async fn list_indexes(&self, schema: &str, table: &str) -> Result<Vec<IndexMeta>> {
        let s = schema.to_string();
        let t = table.to_string();
        self.with_conn(move |c| introspect::list_indexes(c, &s, &t))
            .await
    }

    async fn list_constraints(&self, schema: &str, table: &str) -> Result<Vec<ConstraintMeta>> {
        let s = schema.to_string();
        let t = table.to_string();
        self.with_conn(move |c| introspect::list_constraints(c, &s, &t))
            .await
    }

    async fn build_erd_graph(&self, schema: &str, focus_table: Option<&str>) -> Result<ErdGraph> {
        let s = schema.to_string();
        let f = focus_table.map(str::to_string);
        self.with_conn(move |c| introspect::build_erd_graph(c, &s, f.as_deref()))
            .await
    }

    async fn list_dependents(
        &self,
        _schema: &str,
        _object_name: Option<&str>,
    ) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn get_object_ddl(&self, kind: &str, schema: &str, name: &str) -> Result<String> {
        let k = kind.to_string();
        let s = schema.to_string();
        let n = name.to_string();
        self.with_conn(move |c| introspect::get_object_ddl(c, &k, &s, &n))
            .await
    }

    async fn export_query_to_csv(&self, sql: &str, path: &Path) -> Result<usize> {
        let sql_owned = sql.to_string();
        let path_owned = path.to_path_buf();
        self.with_conn(move |c| {
            let mut stmt = c
                .prepare(&sql_owned)
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            let col_count = stmt.column_count();
            let col_names: Vec<String> = (0..col_count)
                .map(|i| stmt.column_name(i).unwrap_or("").to_string())
                .collect();

            let file = File::create(&path_owned)
                .map_err(|e| QuerynError::Storage(format!("failed to create CSV file: {e}")))?;
            let mut writer = csv::Writer::from_writer(BufWriter::new(file));
            writer
                .write_record(&col_names)
                .map_err(|e| QuerynError::Storage(format!("write CSV header: {e}")))?;

            let mut rows = stmt
                .query([])
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            let mut count = 0usize;
            while let Some(row) = rows
                .next()
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?
            {
                let mut record = Vec::with_capacity(col_count);
                for i in 0..col_count {
                    let cell = row
                        .get_ref(i)
                        .map(value_ref_to_cell)
                        .unwrap_or(CellValue::Null);
                    record.push(if cell.is_null() {
                        String::new()
                    } else {
                        cell.display_text()
                    });
                }
                writer
                    .write_record(&record)
                    .map_err(|e| QuerynError::Storage(format!("write CSV row: {e}")))?;
                count += 1;
            }
            writer
                .flush()
                .map_err(|e| QuerynError::Storage(format!("flush CSV: {e}")))?;
            Ok(count)
        })
        .await
    }

    async fn export_query_to_json(&self, sql: &str, path: &Path) -> Result<usize> {
        let sql_owned = sql.to_string();
        let path_owned = path.to_path_buf();
        self.with_conn(move |c| {
            let mut stmt = c
                .prepare(&sql_owned)
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            let col_count = stmt.column_count();
            let col_names: Vec<String> = (0..col_count)
                .map(|i| stmt.column_name(i).unwrap_or("").to_string())
                .collect();

            let file = File::create(&path_owned)
                .map_err(|e| QuerynError::Storage(format!("failed to create JSON file: {e}")))?;
            let mut writer = BufWriter::new(file);
            writer
                .write_all(b"[\n")
                .map_err(|e| QuerynError::Storage(format!("write JSON: {e}")))?;

            let mut rows = stmt
                .query([])
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?;
            let mut count = 0usize;
            while let Some(row) = rows
                .next()
                .map_err(|e| QuerynError::Query(format_sqlite_error(&e)))?
            {
                let mut obj = serde_json::Map::with_capacity(col_count);
                for (i, col_name) in col_names.iter().enumerate() {
                    let cell = row
                        .get_ref(i)
                        .map(value_ref_to_cell)
                        .unwrap_or(CellValue::Null);
                    obj.insert(col_name.clone(), cell.to_json_value());
                }
                if count > 0 {
                    writer
                        .write_all(b",\n")
                        .map_err(|e| QuerynError::Storage(format!("write JSON: {e}")))?;
                }
                serde_json::to_writer(&mut writer, &serde_json::Value::Object(obj))
                    .map_err(|e| QuerynError::Storage(format!("serialize JSON row: {e}")))?;
                count += 1;
            }
            writer
                .write_all(b"\n]\n")
                .map_err(|e| QuerynError::Storage(format!("write JSON footer: {e}")))?;
            writer
                .flush()
                .map_err(|e| QuerynError::Storage(format!("flush JSON: {e}")))?;
            Ok(count)
        })
        .await
    }

    async fn export_database_tables(
        &self,
        _database: &str,
        dest_dir: &Path,
        as_json: bool,
    ) -> Result<(usize, u64)> {
        let schemas = self.list_schemas().await?;
        let d = DriverDialect::sqlite();
        let ext = if as_json { "json" } else { "csv" };
        let mut table_count = 0usize;
        let mut total_rows = 0u64;

        for schema in schemas {
            let tables = self.list_objects(&schema.name, ObjectKind::Table).await?;
            for tbl in tables {
                let sql = format!(
                    "SELECT * FROM {}",
                    d.quote_qualified(&schema.name, &tbl.name)
                );
                let safe_schema = schema
                    .name
                    .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
                let safe_table = tbl
                    .name
                    .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
                let file_path = dest_dir.join(format!("{safe_schema}.{safe_table}.{ext}"));
                let n = if as_json {
                    self.export_query_to_json(&sql, &file_path).await?
                } else {
                    self.export_query_to_csv(&sql, &file_path).await?
                };
                table_count += 1;
                total_rows += n as u64;
            }
        }
        Ok((table_count, total_rows))
    }

    async fn backup_database(
        &self,
        _database: &str,
        dest_path: &Path,
        _tool_bin_dir: Option<&str>,
    ) -> Result<Option<FallbackDumpReport>> {
        let dest = dest_path.to_path_buf();
        self.with_conn(move |c| dump::backup_sqlite(c, &dest)).await
    }

    async fn restore_database(
        &self,
        _database: &str,
        src_path: &Path,
        _tool_bin_dir: Option<&str>,
    ) -> Result<()> {
        let src = src_path.to_path_buf();
        self.with_conn(move |c| dump::restore_sqlite_sql(c, &src))
            .await
    }
}

fn format_sqlite_error(err: &rusqlite::Error) -> String {
    match err {
        rusqlite::Error::SqliteFailure(e, _)
            if e.code == rusqlite::ErrorCode::OperationInterrupted =>
        {
            "Query cancelled by user (SQLite interrupt)".to_string()
        }
        other => other.to_string(),
    }
}

fn build_sqlite_explain_plan(rows: &[(i64, i64, String)], raw_text: String) -> ExplainPlan {
    let mut children_by_parent: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    for (id, parent, detail) in rows {
        children_by_parent
            .entry(*parent)
            .or_default()
            .push((*id, detail.clone()));
    }

    fn build_node(id: i64, detail: String, map: &HashMap<i64, Vec<(i64, String)>>) -> PlanNode {
        let upper = detail.to_ascii_uppercase();
        let node_type = if upper.starts_with("SCAN ") && !upper.contains("USING INDEX") {
            "Seq Scan".to_string()
        } else if upper.starts_with("SEARCH ") {
            "Index Search".to_string()
        } else {
            "Plan Step".to_string()
        };
        let kids = map
            .get(&id)
            .map(|list| {
                list.iter()
                    .map(|(cid, cdetail)| build_node(*cid, cdetail.clone(), map))
                    .collect()
            })
            .unwrap_or_default();

        PlanNode {
            node_type,
            relation_name: None,
            schema: None,
            alias: None,
            index_name: None,
            startup_cost: None,
            total_cost: None,
            plan_rows: None,
            actual_rows: None,
            actual_total_time_ms: None,
            actual_loops: None,
            shared_hit_blocks: None,
            shared_read_blocks: None,
            filter: Some(detail),
            index_cond: None,
            children: kids,
        }
    }

    let top_nodes: Vec<PlanNode> = children_by_parent
        .get(&0)
        .map(|list| {
            list.iter()
                .map(|(id, detail)| build_node(*id, detail.clone(), &children_by_parent))
                .collect()
        })
        .unwrap_or_default();

    let root = if top_nodes.len() == 1 {
        top_nodes.into_iter().next().unwrap()
    } else {
        PlanNode {
            node_type: "SQLite Query Plan".into(),
            relation_name: None,
            schema: None,
            alias: None,
            index_name: None,
            startup_cost: None,
            total_cost: None,
            plan_rows: None,
            actual_rows: None,
            actual_total_time_ms: None,
            actual_loops: None,
            shared_hit_blocks: None,
            shared_read_blocks: None,
            filter: None,
            index_cond: None,
            children: top_nodes,
        }
    };

    ExplainPlan {
        root,
        planning_time_ms: None,
        execution_time_ms: None,
        raw_json: raw_text,
    }
}
