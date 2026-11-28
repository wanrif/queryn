use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use url::Url;
use uuid::Uuid;

use crate::{DriverKind, QuerynError, Result};

/// TLS / SSL mode for PostgreSQL connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
}

impl SslMode {
    pub const ALL: [SslMode; 3] = [SslMode::Disable, SslMode::Prefer, SslMode::Require];

    pub fn as_str(&self) -> &'static str {
        match self {
            SslMode::Disable => "disable",
            SslMode::Prefer => "prefer",
            SslMode::Require => "require",
        }
    }
}

impl fmt::Display for SslMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SslMode {
    type Err = QuerynError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "disable" => Ok(SslMode::Disable),
            "prefer" => Ok(SslMode::Prefer),
            "require" | "verify-ca" | "verify-full" => Ok(SslMode::Require),
            other => Err(QuerynError::InvalidConfig(format!(
                "unsupported sslmode '{other}' (expected disable, prefer, or require)"
            ))),
        }
    }
}

/// A password wrapper that never reveals its contents in Debug or Display output.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretPassword(String);

impl SecretPassword {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Environment / color tag for visually distinguishing connections (e.g. Prod vs Local).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionEnvironment {
    #[default]
    None,
    Local,
    Development,
    Staging,
    Production,
}

impl ConnectionEnvironment {
    pub const ALL: [ConnectionEnvironment; 5] = [
        ConnectionEnvironment::None,
        ConnectionEnvironment::Local,
        ConnectionEnvironment::Development,
        ConnectionEnvironment::Staging,
        ConnectionEnvironment::Production,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Local => "local",
            Self::Development => "development",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Local => "Local",
            Self::Development => "Dev",
            Self::Staging => "Staging",
            Self::Production => "Prod",
        }
    }

    pub fn badge_text(&self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Local => Some("LOCAL"),
            Self::Development => Some("DEV"),
            Self::Staging => Some("STG"),
            Self::Production => Some("PROD"),
        }
    }
}

impl fmt::Display for ConnectionEnvironment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl FromStr for ConnectionEnvironment {
    type Err = QuerynError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "none" => Ok(Self::None),
            "local" => Ok(Self::Local),
            "dev" | "development" => Ok(Self::Development),
            "stg" | "staging" => Ok(Self::Staging),
            "prod" | "production" => Ok(Self::Production),
            other => Err(QuerynError::InvalidConfig(format!(
                "unsupported environment '{other}'"
            ))),
        }
    }
}

/// Optional SSH bastion tunnel configuration for reaching private PostgreSQL servers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SshTunnelConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Optional path to an SSH private key file (uses ssh-agent / default keys when empty).
    #[serde(default)]
    pub private_key_path: Option<String>,
}

impl SshTunnelConfig {
    pub fn effective_port(&self) -> u16 {
        if self.port == 0 { 22 } else { self.port }
    }
}

/// Non-secret database connection configuration persisted in local storage.
///
/// Passwords are intentionally excluded from this struct and stored only in the OS keychain
/// (and only for drivers where [`DriverKind::uses_password`] is true).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: Uuid,
    #[serde(default)]
    pub driver: DriverKind,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub ssl_mode: SslMode,
    #[serde(default)]
    pub ssl_root_cert: Option<String>,
    #[serde(default)]
    pub ssl_client_cert: Option<String>,
    #[serde(default)]
    pub ssl_client_key: Option<String>,
    #[serde(default)]
    pub ssh_tunnel: Option<SshTunnelConfig>,
    /// SQLite database file path (or `:memory:`). Used only when `driver == DriverKind::Sqlite`.
    #[serde(default)]
    pub sqlite_path: Option<String>,
    /// SQLite: create the file if it does not exist when opening.
    #[serde(default)]
    pub sqlite_create_if_missing: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub environment: ConnectionEnvironment,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ConnectionConfig {
    pub fn new(
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        database: impl Into<String>,
        username: impl Into<String>,
        ssl_mode: SslMode,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            driver: DriverKind::Postgres,
            name: name.into(),
            host: host.into(),
            port,
            database: database.into(),
            username: username.into(),
            ssl_mode,
            ssl_root_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
            ssh_tunnel: None,
            sqlite_path: None,
            sqlite_create_if_missing: false,
            read_only: false,
            environment: ConnectionEnvironment::None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn new_sqlite(
        name: impl Into<String>,
        path: impl Into<String>,
        read_only: bool,
        create_if_missing: bool,
    ) -> Self {
        let now = Utc::now();
        let path_str = path.into();
        Self {
            id: Uuid::new_v4(),
            driver: DriverKind::Sqlite,
            name: name.into(),
            host: String::new(),
            port: 0,
            database: "main".into(),
            username: String::new(),
            ssl_mode: SslMode::Disable,
            ssl_root_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
            ssh_tunnel: None,
            sqlite_path: Some(path_str),
            sqlite_create_if_missing: create_if_missing,
            read_only,
            environment: ConnectionEnvironment::None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn new_mysql(
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        database: impl Into<String>,
        username: impl Into<String>,
        ssl_mode: SslMode,
    ) -> Self {
        let mut cfg = Self::new(name, host, port, database, username, ssl_mode);
        cfg.driver = DriverKind::MySql;
        cfg
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(QuerynError::InvalidConfig(
                "Connection name cannot be empty".into(),
            ));
        }
        match self.driver {
            DriverKind::Sqlite => {
                if self
                    .sqlite_path
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    return Err(QuerynError::InvalidConfig(
                        "SQLite database file path cannot be empty".into(),
                    ));
                }
            }
            DriverKind::Postgres | DriverKind::MySql => {
                if self.host.trim().is_empty() {
                    return Err(QuerynError::InvalidConfig("Host cannot be empty".into()));
                }
                if self.port == 0 {
                    return Err(QuerynError::InvalidConfig(
                        "Port must be between 1 and 65535".into(),
                    ));
                }
                if self.username.trim().is_empty() {
                    return Err(QuerynError::InvalidConfig(
                        "Username cannot be empty".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Database name used for the initial server connection (`postgres` for Postgres if left blank,
    /// `main` for SQLite, or the configured database name).
    pub fn effective_database(&self) -> &str {
        let trimmed = self.database.trim();
        match self.driver {
            DriverKind::Postgres => {
                if trimmed.is_empty() {
                    "postgres"
                } else {
                    trimmed
                }
            }
            DriverKind::Sqlite => {
                if trimmed.is_empty() {
                    "main"
                } else {
                    trimmed
                }
            }
            DriverKind::MySql => trimmed,
        }
    }

    /// Clone this server configuration targeting a specific database on the same server.
    pub fn with_database(&self, database: impl Into<String>) -> Self {
        let mut cloned = self.clone();
        cloned.database = database.into();
        cloned
    }

    pub fn display_address(&self) -> String {
        if self.driver == DriverKind::Sqlite {
            return self
                .sqlite_path
                .clone()
                .unwrap_or_else(|| ":memory:".into());
        }
        let db = self.database.trim();
        if db.is_empty() {
            format!("{}@{}:{}", self.username, self.host, self.port)
        } else {
            format!("{}@{}:{}/{}", self.username, self.host, self.port, db)
        }
    }
}

/// Parse a `postgres://` or `postgresql://` connection string into a [`ConnectionConfig`]
/// and an optional [`SecretPassword`].
pub fn parse_connection_string(
    input: &str,
) -> Result<(ConnectionConfig, Option<SecretPassword>)> {
    let trimmed = input.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|e| QuerynError::InvalidConfig(format!("invalid connection URL: {e}")))?;

    match parsed.scheme() {
        "postgres" | "postgresql" => {}
        other => {
            return Err(QuerynError::InvalidConfig(format!(
                "unsupported URL scheme '{other}' (expected postgres:// or postgresql://)"
            )));
        }
    }

    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .unwrap_or("localhost")
        .to_string();
    let port = parsed.port().unwrap_or(5432);
    let database = parsed.path().trim_start_matches('/').to_string();
    let username = if parsed.username().is_empty() {
        "postgres".to_string()
    } else {
        percent_decode(parsed.username())
    };
    let password = parsed
        .password()
        .map(|p| SecretPassword::new(percent_decode(p)));

    let mut ssl_mode = SslMode::Prefer;
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("sslmode") {
            ssl_mode = v.parse()?;
        }
    }

    let name = if database.is_empty() {
        format!("{host}:{port}")
    } else {
        format!("{host}/{database}")
    };
    let cfg = ConnectionConfig::new(name, host, port, database, username, ssl_mode);
    Ok((cfg, password))
}

/// Parse a `mysql://` or `mariadb://` connection string into a [`ConnectionConfig`]
/// and an optional [`SecretPassword`].
pub fn parse_mysql_connection_string(
    input: &str,
) -> Result<(ConnectionConfig, Option<SecretPassword>)> {
    let trimmed = input.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|e| QuerynError::InvalidConfig(format!("invalid connection URL: {e}")))?;

    match parsed.scheme() {
        "mysql" | "mariadb" => {}
        other => {
            return Err(QuerynError::InvalidConfig(format!(
                "unsupported URL scheme '{other}' (expected mysql:// or mariadb://)"
            )));
        }
    }

    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .unwrap_or("localhost")
        .to_string();
    let port = parsed.port().unwrap_or(3306);
    let database = parsed.path().trim_start_matches('/').to_string();
    let username = if parsed.username().is_empty() {
        "root".to_string()
    } else {
        percent_decode(parsed.username())
    };
    let password = parsed
        .password()
        .map(|p| SecretPassword::new(percent_decode(p)));

    let mut ssl_mode = SslMode::Prefer;
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("sslmode") || k.eq_ignore_ascii_case("ssl-mode") {
            ssl_mode = v.parse()?;
        }
    }

    let name = if database.is_empty() {
        format!("{host}:{port}")
    } else {
        format!("{host}/{database}")
    };
    let cfg = ConnectionConfig::new_mysql(name, host, port, database, username, ssl_mode);
    Ok((cfg, password))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_password_redacts_in_debug() {
        let secret = SecretPassword::new("super-secret-123");
        let debug_str = format!("{secret:?}");
        assert_eq!(debug_str, "[REDACTED]");
        assert!(!debug_str.contains("super-secret"));
    }

    #[test]
    fn parses_full_postgres_url() {
        let (cfg, pw) = parse_connection_string(
            "postgres://alice:p%40ss@db.example.com:5433/analytics?sslmode=require",
        )
        .expect("should parse valid URL");

        assert_eq!(cfg.host, "db.example.com");
        assert_eq!(cfg.port, 5433);
        assert_eq!(cfg.database, "analytics");
        assert_eq!(cfg.username, "alice");
        assert_eq!(cfg.ssl_mode, SslMode::Require);
        assert_eq!(pw.as_ref().map(|p| p.expose()), Some("p@ss"));
    }

    #[test]
    fn parses_minimal_postgresql_url_with_defaults() {
        let (cfg, pw) =
            parse_connection_string("postgresql://localhost/mydb").expect("should parse");
        assert_eq!(cfg.host, "localhost");
        assert_eq!(cfg.port, 5432);
        assert_eq!(cfg.database, "mydb");
        assert_eq!(cfg.username, "postgres");
        assert_eq!(cfg.ssl_mode, SslMode::Prefer);
        assert!(pw.is_none());
    }

    #[test]
    fn rejects_non_postgres_scheme() {
        let err = parse_connection_string("mysql://localhost/mydb").unwrap_err();
        assert!(matches!(err, QuerynError::InvalidConfig(_)));
    }

    #[test]
    fn server_level_connection_allows_empty_database() {
        let (cfg, _) = parse_connection_string("postgres://alice@localhost:5432").unwrap();
        assert_eq!(cfg.database, "");
        assert_eq!(cfg.effective_database(), "postgres");
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.display_address(), "alice@localhost:5432");

        let db_cfg = cfg.with_database("analytics");
        assert_eq!(db_cfg.effective_database(), "analytics");
        assert_eq!(db_cfg.display_address(), "alice@localhost:5432/analytics");
    }
}
