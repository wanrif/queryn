//! PostgreSQL driver implementation for Queryn.

pub mod ddl;
pub mod driver_impl;
pub mod dump;
pub mod explain;
pub mod export;
pub mod introspect;
pub mod mutate;
pub mod pg_tools;
pub mod query;
pub mod ssh;
pub mod tls;
pub mod types;

pub use driver_impl::PostgresDriver;

use queryn_core::{ConnectionConfig, QuerynError, Result, SecretPassword, SslMode};
use std::sync::Arc;
use std::time::Duration;
use tokio_postgres::{CancelToken, Client, Config, NoTls};

/// An active PostgreSQL connection backed by `tokio-postgres`.
pub struct PgConnection {
    config: ConnectionConfig,
    password: Option<SecretPassword>,
    client: Client,
    cancel_token: CancelToken,
    /// Shared SSH tunnel guard (kept alive for the lifetime of this connection & child DB connections).
    _ssh_tunnel: Option<Arc<ssh::SshTunnelGuard>>,
}

impl PgConnection {
    pub fn config(&self) -> &ConnectionConfig {
        &self.config
    }

    pub fn database_name(&self) -> &str {
        self.config.effective_database()
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.cancel_token.clone()
    }

    /// Open a new connection to a specific database on the same PostgreSQL server.
    pub async fn connect_database(&self, database: &str) -> Result<PgConnection> {
        let db_cfg = self.config.with_database(database);
        connect_with_existing_tunnel(&db_cfg, self.password.as_ref(), self._ssh_tunnel.clone())
            .await
    }

    /// Cancel any currently running query on this connection.
    ///
    /// For `SslMode::Prefer`, `tokio-postgres` natively sends `SSLRequest` and falls back to
    /// plaintext only when the server declines TLS (`'N'`), never on network/handshake errors.
    pub async fn cancel_query(&self) -> Result<()> {
        match self.config.ssl_mode {
            SslMode::Disable => self.cancel_token.cancel_query(NoTls).await.map_err(|e| {
                QuerynError::Connection(format!("cancel failed: {}", format_pg_error(&e)))
            }),
            SslMode::Prefer | SslMode::Require => {
                let tls = tls::make_rustls_connect(&self.config)?;
                self.cancel_token.cancel_query(tls).await.map_err(|e| {
                    QuerynError::Connection(format!("cancel failed: {}", format_pg_error(&e)))
                })
            }
        }
    }

    /// Ping the database server.
    pub async fn ping(&self) -> Result<()> {
        self.client
            .simple_query("SELECT 1")
            .await
            .map_err(|e| QuerynError::Connection(format_pg_error(&e)))?;
        Ok(())
    }

    /// Back up `database` to `dest_path` using `pg_dump` when available, or falling back to
    /// [`Self::dump_database_sql_fallback`] when `pg_dump` is not found (returns `Ok(Some(report))`
    /// when the pure-Rust fallback was used, or `Ok(None)` when `pg_dump` succeeded).
    pub async fn backup_database(
        &self,
        database: &str,
        dest_path: &std::path::Path,
        pg_bin_dir: Option<&str>,
    ) -> Result<Option<dump::FallbackDumpReport>> {
        let Some(pg_dump_path) = pg_tools::resolve_pg_tool("pg_dump", pg_bin_dir) else {
            let report = self.dump_database_sql_fallback(database, dest_path).await?;
            return Ok(Some(report));
        };

        let host = self.config.host.clone();
        let port = self.config.port.to_string();
        let user = self.config.username.clone();
        let ssl_mode = self.config.ssl_mode.as_str().to_string();
        let password = self.password.as_ref().map(|p| p.expose().to_string());
        let db = database.to_string();
        let dest = dest_path.to_path_buf();

        tokio::task::spawn_blocking(move || {
            let ext = dest
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let format_flag = if ext == "dump" || ext == "backup" {
                "-Fc"
            } else {
                "-Fp"
            };

            let mut cmd = std::process::Command::new(&pg_dump_path);
            cmd.args([
                "-h",
                &host,
                "-p",
                &port,
                "-U",
                &user,
                "-d",
                &db,
                format_flag,
                "-f",
            ])
            .arg(&dest)
            .env("PGSSLMODE", &ssl_mode);
            if let Some(pw) = password {
                cmd.env("PGPASSWORD", pw);
            }

            let output = cmd
                .output()
                .map_err(|e| QuerynError::Query(format!("Failed to launch pg_dump: {e}")))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(QuerynError::Query(if stderr.is_empty() {
                    format!("pg_dump exited with status {}", output.status)
                } else {
                    stderr
                }));
            }
            Ok(None)
        })
        .await
        .map_err(|e| QuerynError::Query(format!("Backup task failed: {e}")))?
    }

    /// Restore `src_path` into `database` using `pg_restore` (for `.dump`/`.backup`) or `psql`
    /// (for `.sql`). Password is passed securely via `PGPASSWORD` env var only.
    pub async fn restore_database(
        &self,
        database: &str,
        src_path: &std::path::Path,
        pg_bin_dir: Option<&str>,
    ) -> Result<()> {
        let host = self.config.host.clone();
        let port = self.config.port.to_string();
        let user = self.config.username.clone();
        let ssl_mode = self.config.ssl_mode.as_str().to_string();
        let password = self.password.as_ref().map(|p| p.expose().to_string());
        let db = database.to_string();
        let src = src_path.to_path_buf();
        let override_dir = pg_bin_dir.map(str::to_string);

        tokio::task::spawn_blocking(move || {
            let ext = src
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_archive = ext == "dump" || ext == "backup";
            let program = if is_archive { "pg_restore" } else { "psql" };
            let tool_path = pg_tools::resolve_pg_tool(program, override_dir.as_deref())
                .ok_or_else(|| {
                    QuerynError::Query(format!(
                        "{program} not found. Install PostgreSQL client tools or set the PostgreSQL bin directory in Settings."
                    ))
                })?;

            let mut cmd = std::process::Command::new(&tool_path);
            if is_archive {
                cmd.args([
                    "-h",
                    &host,
                    "-p",
                    &port,
                    "-U",
                    &user,
                    "-d",
                    &db,
                    "--clean",
                    "--if-exists",
                    "--no-owner",
                ])
                .arg(&src);
            } else {
                cmd.args([
                    "-h",
                    &host,
                    "-p",
                    &port,
                    "-U",
                    &user,
                    "-d",
                    &db,
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-f",
                ])
                .arg(&src);
            }
            cmd.env("PGSSLMODE", &ssl_mode);
            if let Some(pw) = password {
                cmd.env("PGPASSWORD", pw);
            }

            let output = cmd.output().map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    QuerynError::Query(format!(
                        "{program} not found on PATH. Install PostgreSQL client tools to use Restore."
                    ))
                } else {
                    QuerynError::Query(format!("Failed to launch {program}: {e}"))
                }
            })?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(QuerynError::Query(if stderr.is_empty() {
                    format!("{program} exited with status {}", output.status)
                } else {
                    stderr
                }));
            }
            Ok(())
        })
        .await
        .map_err(|e| QuerynError::Query(format!("Restore task failed: {e}")))?
    }

    /// Stream-export every user table in `database` to individual CSV or JSON files inside
    /// `dest_dir` (`<schema>.<table>.<ext>`). Returns `(tables_exported, total_rows)`.
    pub async fn export_database_tables(
        &self,
        database: &str,
        dest_dir: &std::path::Path,
        as_json: bool,
    ) -> Result<(usize, u64)> {
        let db_conn = self.connect_database(database).await?;
        let schemas = db_conn.list_schemas().await?;
        let ext = if as_json { "json" } else { "csv" };

        let mut table_count = 0usize;
        let mut total_rows = 0u64;

        for schema in schemas {
            if matches!(schema.name.as_str(), "pg_catalog" | "information_schema") {
                continue;
            }
            let tables = db_conn
                .list_objects(&schema.name, queryn_core::ObjectKind::Table)
                .await?;
            for tbl in tables {
                let q_schema = format!("\"{}\"", schema.name.replace('"', "\"\""));
                let q_table = format!("\"{}\"", tbl.name.replace('"', "\"\""));
                let sql = format!("SELECT * FROM {q_schema}.{q_table}");
                let safe_schema = schema
                    .name
                    .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
                let safe_table = tbl
                    .name
                    .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
                let file_path = dest_dir.join(format!("{safe_schema}.{safe_table}.{ext}"));
                let rows = if as_json {
                    db_conn.export_query_to_json(&sql, &file_path).await?
                } else {
                    db_conn.export_query_to_csv(&sql, &file_path).await?
                };
                table_count += 1;
                total_rows += rows as u64;
            }
        }
        Ok((table_count, total_rows))
    }
}

fn build_pg_config(cfg: &ConnectionConfig, password: Option<&SecretPassword>) -> Config {
    let mut pg_cfg = Config::new();
    pg_cfg
        .host(&cfg.host)
        .port(cfg.port)
        .dbname(cfg.effective_database())
        .user(&cfg.username)
        .application_name("Queryn")
        .connect_timeout(Duration::from_secs(10));

    if let Some(pw) = password
        && !pw.is_empty()
    {
        pg_cfg.password(pw.expose());
    }

    match cfg.ssl_mode {
        SslMode::Disable => {
            pg_cfg.ssl_mode(tokio_postgres::config::SslMode::Disable);
        }
        SslMode::Prefer => {
            pg_cfg.ssl_mode(tokio_postgres::config::SslMode::Prefer);
        }
        SslMode::Require => {
            pg_cfg.ssl_mode(tokio_postgres::config::SslMode::Require);
        }
    }

    pg_cfg
}

/// Establish a new PostgreSQL connection on the current tokio runtime (opening an SSH tunnel
/// first if enabled in `cfg.ssh_tunnel`).
pub async fn connect(
    cfg: &ConnectionConfig,
    password: Option<&SecretPassword>,
) -> Result<PgConnection> {
    cfg.validate()?;
    let tunnel = if let Some(ssh) = cfg.ssh_tunnel.as_ref().filter(|s| s.enabled) {
        Some(Arc::new(
            ssh::SshTunnelGuard::start(ssh, &cfg.host, cfg.port).await?,
        ))
    } else {
        None
    };
    connect_with_existing_tunnel(cfg, password, tunnel).await
}

async fn connect_with_existing_tunnel(
    cfg: &ConnectionConfig,
    password: Option<&SecretPassword>,
    tunnel: Option<Arc<ssh::SshTunnelGuard>>,
) -> Result<PgConnection> {
    cfg.validate()?;
    let mut effective_cfg = cfg.clone();
    if let Some(ref guard) = tunnel {
        effective_cfg.host = "127.0.0.1".to_string();
        effective_cfg.port = guard.local_port();
    }
    let pg_cfg = build_pg_config(&effective_cfg, password);

    let client = match cfg.ssl_mode {
        SslMode::Disable => {
            let (client, connection) = pg_cfg
                .connect(NoTls)
                .await
                .map_err(|e| QuerynError::Connection(format_pg_error(&e)))?;
            tokio::spawn(async move {
                if let Err(err) = connection.await {
                    tracing::warn!("Postgres connection background task ended: {err}");
                }
            });
            client
        }
        SslMode::Require | SslMode::Prefer => {
            let tls = tls::make_rustls_connect(cfg)?;
            let (client, connection) = pg_cfg
                .connect(tls)
                .await
                .map_err(|e| QuerynError::Connection(format_pg_error(&e)))?;
            tokio::spawn(async move {
                if let Err(err) = connection.await {
                    tracing::warn!("Postgres connection background task ended: {err}");
                }
            });
            client
        }
    };

    let cancel_token = client.cancel_token();
    Ok(PgConnection {
        config: cfg.clone(),
        password: password.cloned(),
        client,
        cancel_token,
        _ssh_tunnel: tunnel,
    })
}

/// Test a PostgreSQL connection and return the server version string on success.
pub async fn test_connection(
    cfg: &ConnectionConfig,
    password: Option<&SecretPassword>,
) -> Result<String> {
    let conn = connect(cfg, password).await?;
    let row = conn
        .client()
        .query_one("SELECT version()", &[])
        .await
        .map_err(|e| QuerynError::Connection(format_pg_error(&e)))?;
    let version: String = row.get(0);
    Ok(version)
}

/// Format a `tokio_postgres::Error` into a user-friendly message without leaking secrets.
pub fn format_pg_error(err: &tokio_postgres::Error) -> String {
    if let Some(db_err) = err.as_db_error() {
        let mut msg = format!("{} (SQLSTATE {})", db_err.message(), db_err.code().code());
        if let Some(detail) = db_err.detail() {
            msg.push_str(&format!("\nDetail: {detail}"));
        }
        if let Some(hint) = db_err.hint() {
            msg.push_str(&format!("\nHint: {hint}"));
        }
        if let Some(pos) = db_err.position() {
            match pos {
                tokio_postgres::error::ErrorPosition::Original(p) => {
                    msg.push_str(&format!("\nPosition: {p}"));
                }
                tokio_postgres::error::ErrorPosition::Internal { position, .. } => {
                    msg.push_str(&format!("\nInternal position: {position}"));
                }
            }
        }
        msg
    } else {
        err.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_pg_config_preserves_ssl_modes() {
        let mut cfg = ConnectionConfig::new(
            "test",
            "localhost",
            5432,
            "postgres",
            "postgres",
            SslMode::Prefer,
        );
        let pg_cfg = build_pg_config(&cfg, None);
        assert_eq!(
            pg_cfg.get_ssl_mode(),
            tokio_postgres::config::SslMode::Prefer
        );

        cfg.ssl_mode = SslMode::Require;
        let pg_cfg = build_pg_config(&cfg, None);
        assert_eq!(
            pg_cfg.get_ssl_mode(),
            tokio_postgres::config::SslMode::Require
        );

        cfg.ssl_mode = SslMode::Disable;
        let pg_cfg = build_pg_config(&cfg, None);
        assert_eq!(
            pg_cfg.get_ssl_mode(),
            tokio_postgres::config::SslMode::Disable
        );
    }
}
