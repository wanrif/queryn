//! Driver-neutral database abstraction traits (`Driver`, `DbConnection`, `CancelHandle`)
//! and capability flags (`Capabilities`).
//!
//! All UI features gate behavior through [`Capabilities`] and [`DriverDialect`] rather than
//! scattering driver-specific `if` checks.

use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{
    ColumnMeta, ConnectionConfig, ConstraintMeta, DbObjectInfo, DriverDialect, ErdGraph,
    ExplainPlan, IndexMeta, ObjectKind, QueryEvent, QuerynError, Result, SchemaInfo,
    SecretPassword, SqlDialectKind, StagedMutation,
};

/// Supported database engine families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DriverKind {
    #[default]
    Postgres,
    Sqlite,
    MySql,
}

impl DriverKind {
    pub const ALL: [DriverKind; 3] = [DriverKind::Postgres, DriverKind::Sqlite, DriverKind::MySql];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Sqlite => "sqlite",
            Self::MySql => "mysql",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::Sqlite => "SQLite",
            Self::MySql => "MySQL / MariaDB",
        }
    }

    pub fn default_port(&self) -> Option<u16> {
        match self {
            Self::Postgres => Some(5432),
            Self::Sqlite => None,
            Self::MySql => Some(3306),
        }
    }

    /// True if this driver uses network authentication credentials stored in the OS keychain.
    pub fn uses_password(&self) -> bool {
        match self {
            Self::Postgres | Self::MySql => true,
            Self::Sqlite => false,
        }
    }
}

impl fmt::Display for DriverKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

impl FromStr for DriverKind {
    type Err = QuerynError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "postgres" | "postgresql" | "pg" => Ok(Self::Postgres),
            "sqlite" | "sqlite3" => Ok(Self::Sqlite),
            "mysql" | "mariadb" => Ok(Self::MySql),
            other => Err(QuerynError::InvalidConfig(format!(
                "unsupported driver '{other}' (expected postgres, sqlite, or mysql)"
            ))),
        }
    }
}

/// Supported `EXPLAIN` output formats advertised by a driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExplainFormat {
    Json,
    AnalyzeJson,
    Tree,
    Text,
}

/// Capability matrix describing what a database driver (and connected server flavor/version)
/// supports. UI panels, menus, and dialogs gate features exclusively via these flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// True if databases contain an explicit schema namespace level (Postgres: yes, SQLite attached DBs: yes, MySQL: no — DB == schema).
    pub has_schemas: bool,
    /// True if a single server connection can browse/switch between multiple databases.
    pub has_multiple_databases: bool,
    /// True if DDL statements can be rolled back inside a transaction.
    pub transactional_ddl: bool,
    /// True if running queries can be cancelled via [`DbConnection::cancel_handle`].
    pub supports_cancel: bool,
    /// True if `EXPLAIN` is supported.
    pub supports_explain: bool,
    /// Which `EXPLAIN` formats this driver/server supports.
    pub explain_formats: Vec<ExplainFormat>,
    /// True if materialized views exist (`REFRESH MATERIALIZED VIEW`, etc.).
    pub supports_materialized_views: bool,
    /// True if standalone sequences exist.
    pub supports_sequences: bool,
    /// True if server roles/users exist.
    pub supports_roles: bool,
    /// True if the driver enforces read-only sessions at the server/engine level.
    pub supports_read_only_session: bool,
    /// True if bulk COPY import is supported.
    pub supports_copy_import: bool,
    /// True if tables without a primary key can still be edited via implicit `rowid`.
    pub supports_rowid_edit: bool,
    /// True if `TRUNCATE TABLE` is supported natively (false for SQLite, which uses `DELETE FROM`).
    pub supports_truncate: bool,
    /// True if `DROP ... CASCADE` / `RESTRICT` is supported.
    pub supports_cascade_drop: bool,
    /// True if `CREATE INDEX CONCURRENTLY` is supported.
    pub supports_concurrent_index: bool,
    /// True if native or fallback database backup/restore is supported.
    pub supports_backup_restore: bool,
    /// True if network SSH tunneling applies to this driver.
    pub supports_ssh_tunnel: bool,
    /// True if TLS/SSL applies to this driver.
    pub supports_ssl: bool,
    /// True if `ALTER TABLE ... DROP COLUMN` is supported.
    pub supports_alter_drop_column: bool,
    /// True if `ALTER TABLE ... RENAME COLUMN` is supported.
    pub supports_alter_rename_column: bool,
    /// True if creating/dropping databases from the UI is supported.
    pub supports_create_database: bool,
    /// True if creating/dropping schemas from the UI is supported.
    pub supports_create_schema: bool,
    /// True if duplicating a table (`LIKE ...`) is supported.
    pub supports_duplicate_table: bool,
    /// True if dependent objects can be queried before destructive DDL (`pg_depend`, etc.).
    pub supports_dependencies_lookup: bool,
    /// True if object source / DDL generation is supported.
    pub supports_object_ddl: bool,
    /// True if ER diagram foreign-key introspection is supported.
    pub supports_erd: bool,
    /// True if explicit `BEGIN` / `COMMIT` / `ROLLBACK` transaction controls are supported.
    pub supports_transactions: bool,
    /// True if stored functions / routines are shown in the object browser.
    pub supports_functions: bool,
}

impl Capabilities {
    /// Capabilities for PostgreSQL.
    pub fn postgres() -> Self {
        Self {
            has_schemas: true,
            has_multiple_databases: true,
            transactional_ddl: true,
            supports_cancel: true,
            supports_explain: true,
            explain_formats: vec![ExplainFormat::Json, ExplainFormat::AnalyzeJson],
            supports_materialized_views: true,
            supports_sequences: true,
            supports_roles: true,
            supports_read_only_session: true,
            supports_copy_import: true,
            supports_rowid_edit: false,
            supports_truncate: true,
            supports_cascade_drop: true,
            supports_concurrent_index: true,
            supports_backup_restore: true,
            supports_ssh_tunnel: true,
            supports_ssl: true,
            supports_alter_drop_column: true,
            supports_alter_rename_column: true,
            supports_create_database: true,
            supports_create_schema: true,
            supports_duplicate_table: true,
            supports_dependencies_lookup: true,
            supports_object_ddl: true,
            supports_erd: true,
            supports_transactions: true,
            supports_functions: true,
        }
    }

    /// Capabilities for SQLite (bundled `rusqlite`).
    pub fn sqlite() -> Self {
        Self {
            has_schemas: true,
            has_multiple_databases: false,
            transactional_ddl: true,
            supports_cancel: true,
            supports_explain: true,
            explain_formats: vec![ExplainFormat::Text],
            supports_materialized_views: false,
            supports_sequences: false,
            supports_roles: false,
            supports_read_only_session: true,
            supports_copy_import: false,
            supports_rowid_edit: true,
            supports_truncate: false,
            supports_cascade_drop: false,
            supports_concurrent_index: false,
            supports_backup_restore: true,
            supports_ssh_tunnel: false,
            supports_ssl: false,
            supports_alter_drop_column: true,
            supports_alter_rename_column: true,
            supports_create_database: false,
            supports_create_schema: false,
            supports_duplicate_table: true,
            supports_dependencies_lookup: false,
            supports_object_ddl: true,
            supports_erd: true,
            supports_transactions: true,
            supports_functions: false,
        }
    }

    /// Capabilities for MySQL 8.x / MariaDB (flavor-tuned via `supports_explain_analyze`).
    pub fn mysql(supports_explain_analyze: bool) -> Self {
        let mut explain_formats = vec![ExplainFormat::Json];
        if supports_explain_analyze {
            explain_formats.push(ExplainFormat::AnalyzeJson);
        }
        Self {
            has_schemas: false,
            has_multiple_databases: true,
            transactional_ddl: false,
            supports_cancel: true,
            supports_explain: true,
            explain_formats,
            supports_materialized_views: false,
            supports_sequences: false,
            supports_roles: true,
            supports_read_only_session: true,
            supports_copy_import: false,
            supports_rowid_edit: false,
            supports_truncate: true,
            supports_cascade_drop: false,
            supports_concurrent_index: false,
            supports_backup_restore: true,
            supports_ssh_tunnel: true,
            supports_ssl: true,
            supports_alter_drop_column: true,
            supports_alter_rename_column: true,
            supports_create_database: true,
            supports_create_schema: false,
            supports_duplicate_table: true,
            supports_dependencies_lookup: false,
            supports_object_ddl: true,
            supports_erd: true,
            supports_transactions: true,
            supports_functions: true,
        }
    }

    pub fn supports_explain_analyze(&self) -> bool {
        self.supports_explain && self.explain_formats.contains(&ExplainFormat::AnalyzeJson)
    }

    /// Object categories supported by this driver for the schema tree.
    pub fn supported_object_kinds(&self) -> Vec<ObjectKind> {
        let mut kinds = vec![ObjectKind::Table, ObjectKind::View];
        if self.supports_materialized_views {
            kinds.push(ObjectKind::MaterializedView);
        }
        if self.supports_functions {
            kinds.push(ObjectKind::Function);
        }
        kinds
    }
}

/// A database object that depends on a target object (used in destructive DDL confirmation dialogs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependentObject {
    pub kind: String,
    pub schema: String,
    pub name: String,
}

/// Summary returned when a pure-Rust SQL dump fallback is used instead of native CLI tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackDumpReport {
    pub tables: usize,
    pub rows: u64,
    pub sequences: usize,
    pub indexes: usize,
}

/// Handle capable of cancelling an in-flight query without holding a lock on the connection.
#[async_trait]
pub trait CancelHandle: Send + Sync {
    async fn cancel(&self) -> Result<()>;
}

/// Factory / descriptor for a database driver (PostgreSQL, SQLite, MySQL/MariaDB).
#[async_trait]
pub trait Driver: Send + Sync {
    fn kind(&self) -> DriverKind;
    fn display_name(&self) -> &'static str;
    fn default_port(&self) -> Option<u16>;
    fn capabilities(&self) -> Capabilities;
    fn dialect(&self) -> DriverDialect;

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
    ) -> Result<Arc<dyn DbConnection>>;

    async fn test_connection(
        &self,
        cfg: &ConnectionConfig,
        password: Option<&SecretPassword>,
    ) -> Result<String>;
}

/// An active, driver-neutral database connection used by the UI and workspace.
#[async_trait]
pub trait DbConnection: Send + Sync {
    fn driver_kind(&self) -> DriverKind;
    fn config(&self) -> &ConnectionConfig;
    fn database_name(&self) -> &str;
    fn capabilities(&self) -> Capabilities;
    fn dialect(&self) -> DriverDialect;
    fn sql_dialect_kind(&self) -> SqlDialectKind;

    async fn ping(&self) -> Result<()>;
    async fn server_version(&self) -> Result<String>;

    /// Open a connection targeting another database on the same server (reusing tunnels if any).
    async fn connect_database(&self, database: &str) -> Result<Arc<dyn DbConnection>>;

    /// Return a lock-free cancel handle if supported by this driver.
    fn cancel_handle(&self) -> Option<Arc<dyn CancelHandle>>;

    /// Convenience method to cancel any running query on this connection.
    async fn cancel_query(&self) -> Result<()> {
        match self.cancel_handle() {
            Some(handle) => handle.cancel().await,
            None => Err(QuerynError::Query(
                "Query cancellation is not supported by this driver.".into(),
            )),
        }
    }

    /// Execute a query and stream columns/rows/summary over a bounded channel.
    fn execute_streaming(self: Arc<Self>, sql: String, row_limit: usize)
        -> mpsc::Receiver<QueryEvent>;

    /// Execute a raw SQL batch (used for `BEGIN`/`COMMIT`/`ROLLBACK` and simple DDL).
    async fn execute_batch(&self, sql: &str) -> Result<()>;

    /// Execute one or more DDL statements, using a transaction when supported and allowed.
    async fn execute_ddl_script(&self, statements: &[String]) -> Result<()>;

    /// Commit staged cell/row mutations atomically in a transaction.
    async fn commit_staged_mutations(&self, mutations: &[StagedMutation]) -> Result<u64>;

    /// Render a human-readable SQL preview for staged mutations.
    fn preview_staged_mutations(&self, mutations: &[StagedMutation]) -> String;

    /// Run `EXPLAIN` (or `EXPLAIN ANALYZE`) and return a parsed execution plan.
    async fn explain_query(&self, sql: &str, analyze: bool) -> Result<ExplainPlan>;

    /// Classify whether `sql` alters database schema/objects (for auto-refreshing the tree).
    fn is_ddl_statement(&self, sql: &str) -> bool;

    // -- Introspection --

    async fn list_databases(&self) -> Result<Vec<String>>;
    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>>;
    async fn list_objects(&self, schema: &str, kind: ObjectKind) -> Result<Vec<DbObjectInfo>>;
    async fn list_columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnMeta>>;
    async fn list_indexes(&self, schema: &str, table: &str) -> Result<Vec<IndexMeta>>;
    async fn list_constraints(&self, schema: &str, table: &str) -> Result<Vec<ConstraintMeta>>;
    async fn build_erd_graph(
        &self,
        schema: &str,
        focus_table: Option<&str>,
    ) -> Result<ErdGraph>;
    async fn list_dependents(
        &self,
        schema: &str,
        object_name: Option<&str>,
    ) -> Result<Vec<String>>;
    async fn get_object_ddl(&self, kind: &str, schema: &str, name: &str) -> Result<String>;

    // -- Export / Backup / Restore --

    async fn export_query_to_csv(&self, sql: &str, path: &Path) -> Result<usize>;
    async fn export_query_to_json(&self, sql: &str, path: &Path) -> Result<usize>;
    async fn export_database_tables(
        &self,
        database: &str,
        dest_dir: &Path,
        as_json: bool,
    ) -> Result<(usize, u64)>;
    async fn backup_database(
        &self,
        database: &str,
        dest_path: &Path,
        tool_bin_dir: Option<&str>,
    ) -> Result<Option<FallbackDumpReport>>;
    async fn restore_database(
        &self,
        database: &str,
        src_path: &Path,
        tool_bin_dir: Option<&str>,
    ) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_kind_roundtrip_and_defaults() {
        assert_eq!(DriverKind::from_str("postgres").unwrap(), DriverKind::Postgres);
        assert_eq!(DriverKind::from_str("sqlite").unwrap(), DriverKind::Sqlite);
        assert_eq!(DriverKind::from_str("mariadb").unwrap(), DriverKind::MySql);
        assert_eq!(DriverKind::Postgres.default_port(), Some(5432));
        assert_eq!(DriverKind::Sqlite.default_port(), None);
        assert_eq!(DriverKind::MySql.default_port(), Some(3306));
        assert!(DriverKind::Postgres.uses_password());
        assert!(!DriverKind::Sqlite.uses_password());
        assert!(DriverKind::MySql.uses_password());
    }

    #[test]
    fn postgres_capabilities_include_expected_features() {
        let caps = Capabilities::postgres();
        assert!(caps.has_schemas);
        assert!(caps.has_multiple_databases);
        assert!(caps.transactional_ddl);
        assert!(caps.supports_cancel);
        assert!(caps.supports_explain_analyze());
        assert!(caps.supports_materialized_views);
        assert!(!caps.supports_rowid_edit);
    }
}
