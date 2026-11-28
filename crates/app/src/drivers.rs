//! Central database driver registry for the Queryn desktop app.
//!
//! This is the ONLY module in `crates/app` that imports concrete driver crates
//! (`queryn_driver_postgres`, and later `queryn_driver_sqlite` / `queryn_driver_mysql`).
//! All UI views and workspace logic operate strictly through `queryn_core::{Driver, DbConnection}`.

use std::path::PathBuf;
use std::sync::Arc;

use queryn_core::{
    Capabilities, ConnectionConfig, DbConnection, Driver, DriverKind, Result, SecretPassword,
};
use queryn_driver_mysql::MySqlDriver;
use queryn_driver_postgres::PostgresDriver;
use queryn_driver_sqlite::SqliteDriver;

/// Look up the [`Driver`] implementation for a [`DriverKind`].
pub fn driver_for(kind: DriverKind) -> Result<Arc<dyn Driver>> {
    match kind {
        DriverKind::Postgres => Ok(Arc::new(PostgresDriver)),
        DriverKind::Sqlite => Ok(Arc::new(SqliteDriver)),
        DriverKind::MySql => Ok(Arc::new(MySqlDriver)),
    }
}

/// Capabilities advertised for `kind` before connecting.
#[allow(dead_code)]
pub fn capabilities_for(kind: DriverKind) -> Result<Capabilities> {
    Ok(driver_for(kind)?.capabilities())
}

/// Open a new driver-neutral database connection for `cfg`.
pub async fn connect(
    cfg: &ConnectionConfig,
    password: Option<&SecretPassword>,
) -> Result<Arc<dyn DbConnection>> {
    driver_for(cfg.driver)?.connect(cfg, password).await
}

/// Test a connection configuration and return the server version string on success.
pub async fn test_connection(
    cfg: &ConnectionConfig,
    password: Option<&SecretPassword>,
) -> Result<String> {
    driver_for(cfg.driver)?.test_connection(cfg, password).await
}

/// Probe for PostgreSQL CLI tools (`pg_dump`, `pg_restore`, `psql`) for the Settings status indicator.
pub fn resolve_pg_tool(tool: &str, override_dir: Option<&str>) -> Option<PathBuf> {
    queryn_driver_postgres::pg_tools::resolve_pg_tool(tool, override_dir)
}
