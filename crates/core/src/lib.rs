//! Core domain types, database driver traits, and errors for Queryn.
//!
//! This crate has no UI dependencies and no database-specific driver code.

pub mod autocomplete;
pub mod connection;
pub mod dialect;
pub mod driver;
pub mod explain;
pub mod export;
pub mod history;
pub mod mutation;
pub mod query;
pub mod schema;
pub mod settings;
pub mod sql;
pub mod ssh;

pub use autocomplete::{
    HoveredRelation, SqlSuggestion, SuggestionKind, resolve_hovered_relation, suggest_completions,
};
pub use connection::{
    ConnectionConfig, ConnectionEnvironment, SecretPassword, SshTunnelConfig, SslMode,
    parse_connection_string, parse_mysql_connection_string,
};
pub use dialect::{DriverDialect, SqlDialectKind, validate_default_expression};
pub use driver::{
    CancelHandle, Capabilities, DbConnection, DependentObject, Driver, DriverKind, ExplainFormat,
    FallbackDumpReport,
};
pub use explain::{ExplainPlan, PlanNode, parse_explain_json};
pub use export::{export_rows_to_csv, export_rows_to_json};
pub use history::{QueryHistoryEntry, SavedQuery};
pub use mutation::{StagedMutation, TypedParam};
pub use query::{CellValue, ColumnInfo, DEFAULT_ROW_LIMIT, QueryEvent, QuerySummary};
pub use schema::{
    ColumnMeta, ConstraintMeta, DbObjectInfo, ErdGraph, ErdTableNode, ForeignKeyEdge, IndexMeta,
    ObjectKind, SchemaCache, SchemaInfo,
};
pub use settings::{AppSettings, ThemePreference};
pub use sql::{
    SqlStatement, extract_executable_sql, find_unsafe_mutation_without_where, format_sql,
    is_read_only_sql, split_statements,
};
pub use ssh::SshTunnelGuard;
use thiserror::Error;

/// Core error type for Queryn domain and driver operations.
#[derive(Debug, Error)]
pub enum QuerynError {
    #[error("connection error: {0}")]
    Connection(String),

    #[error("query error: {0}")]
    Query(String),

    #[error("query cancelled")]
    Cancelled,

    #[error("storage error: {0}")]
    Storage(String),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
}

pub type Result<T> = std::result::Result<T, QuerynError>;
