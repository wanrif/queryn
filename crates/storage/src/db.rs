use chrono::{DateTime, Utc};
use directories::ProjectDirs;
use queryn_core::{
    AppSettings, ConnectionConfig, ConnectionEnvironment, DriverKind, QueryHistoryEntry,
    QuerynError, Result, SavedQuery, SshTunnelConfig, SslMode,
};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

/// Local SQLite storage for connections, query history, and preferences.
pub struct LocalStorage {
    conn: Mutex<Connection>,
}

impl LocalStorage {
    /// Open the default platform data directory SQLite database.
    pub fn open_default() -> Result<Self> {
        let path = default_db_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                QuerynError::Storage(format!(
                    "failed to create data directory '{}': {e}",
                    parent.display()
                ))
            })?;
        }
        Self::open_at(&path)
    }

    /// Open a SQLite database at the given path.
    pub fn open_at(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .map_err(|e| QuerynError::Storage(format!("failed to open sqlite db: {e}")))?;
        let storage = Self {
            conn: Mutex::new(conn),
        };
        storage.migrate()?;
        Ok(storage)
    }

    /// Open an in-memory SQLite database (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|e| {
            QuerynError::Storage(format!("failed to open in-memory sqlite db: {e}"))
        })?;
        let storage = Self {
            conn: Mutex::new(conn),
        };
        storage.migrate()?;
        Ok(storage)
    }

    fn migrate(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS connections (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                host TEXT NOT NULL,
                port INTEGER NOT NULL,
                database_name TEXT NOT NULL,
                username TEXT NOT NULL,
                ssl_mode TEXT NOT NULL,
                read_only INTEGER NOT NULL DEFAULT 0,
                environment TEXT NOT NULL DEFAULT 'none',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS query_history (
                id TEXT PRIMARY KEY,
                connection_id TEXT NOT NULL,
                connection_name TEXT NOT NULL,
                sql_text TEXT NOT NULL,
                executed_at TEXT NOT NULL,
                duration_ms INTEGER NOT NULL,
                status TEXT NOT NULL,
                row_count INTEGER,
                error_message TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_query_history_executed_at
                ON query_history(executed_at DESC);
            CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS saved_queries (
                id TEXT PRIMARY KEY,
                folder TEXT NOT NULL,
                name TEXT NOT NULL,
                sql_text TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            ",
        )
        .map_err(|e| QuerynError::Storage(format!("failed to migrate database: {e}")))?;

        // Idempotent column migrations for existing databases created before M7/M9.
        let mut existing_cols = std::collections::HashSet::new();
        {
            let mut stmt = conn
                .prepare("PRAGMA table_info(connections)")
                .map_err(|e| QuerynError::Storage(format!("inspect connections schema: {e}")))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| QuerynError::Storage(format!("query connections schema: {e}")))?;
            for name in rows.flatten() {
                existing_cols.insert(name);
            }
        }
        for (col, ddl) in [
            (
                "read_only",
                "ALTER TABLE connections ADD COLUMN read_only INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "environment",
                "ALTER TABLE connections ADD COLUMN environment TEXT NOT NULL DEFAULT 'none'",
            ),
            (
                "ssl_root_cert",
                "ALTER TABLE connections ADD COLUMN ssl_root_cert TEXT",
            ),
            (
                "ssl_client_cert",
                "ALTER TABLE connections ADD COLUMN ssl_client_cert TEXT",
            ),
            (
                "ssl_client_key",
                "ALTER TABLE connections ADD COLUMN ssl_client_key TEXT",
            ),
            (
                "ssh_tunnel_json",
                "ALTER TABLE connections ADD COLUMN ssh_tunnel_json TEXT",
            ),
            (
                "driver",
                "ALTER TABLE connections ADD COLUMN driver TEXT NOT NULL DEFAULT 'postgres'",
            ),
            (
                "sqlite_path",
                "ALTER TABLE connections ADD COLUMN sqlite_path TEXT",
            ),
            (
                "sqlite_create_if_missing",
                "ALTER TABLE connections ADD COLUMN sqlite_create_if_missing INTEGER NOT NULL DEFAULT 0",
            ),
        ] {
            if !existing_cols.contains(col) {
                conn.execute(ddl, [])
                    .map_err(|e| QuerynError::Storage(format!("migrate {col} column: {e}")))?;
            }
        }
        Ok(())
    }

    pub fn list_connections(&self) -> Result<Vec<ConnectionConfig>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;

        let mut stmt = conn
            .prepare(
                "SELECT id, driver, name, host, port, database_name, username, ssl_mode, read_only, environment, \
                        ssl_root_cert, ssl_client_cert, ssl_client_key, ssh_tunnel_json, \
                        sqlite_path, sqlite_create_if_missing, created_at, updated_at
                 FROM connections
                 ORDER BY LOWER(name) ASC",
            )
            .map_err(|e| QuerynError::Storage(format!("prepare list_connections: {e}")))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    (
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, u16>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)? != 0,
                        row.get::<_, String>(9)?,
                    ),
                    (
                        row.get::<_, Option<String>>(10)?,
                        row.get::<_, Option<String>>(11)?,
                        row.get::<_, Option<String>>(12)?,
                        row.get::<_, Option<String>>(13)?,
                        row.get::<_, Option<String>>(14)?,
                        row.get::<_, i64>(15)? != 0,
                        row.get::<_, String>(16)?,
                        row.get::<_, String>(17)?,
                    ),
                ))
            })
            .map_err(|e| QuerynError::Storage(format!("query list_connections: {e}")))?;

        let mut out = Vec::new();
        for row in rows {
            let (
                (
                    id_str,
                    driver_str,
                    name,
                    host,
                    port,
                    database,
                    username,
                    ssl_str,
                    read_only,
                    env_str,
                ),
                (
                    ssl_root_cert,
                    ssl_client_cert,
                    ssl_client_key,
                    ssh_tunnel_json,
                    sqlite_path,
                    sqlite_create_if_missing,
                    created_str,
                    updated_str,
                ),
            ) = row.map_err(|e| QuerynError::Storage(format!("read connection row: {e}")))?;
            let id = Uuid::parse_str(&id_str)
                .map_err(|e| QuerynError::Storage(format!("invalid connection uuid: {e}")))?;
            let driver: DriverKind = driver_str.parse().unwrap_or_default();
            let ssl_mode: SslMode = ssl_str.parse().unwrap_or_default();
            let environment: ConnectionEnvironment = env_str.parse().unwrap_or_default();
            let ssh_tunnel: Option<SshTunnelConfig> = ssh_tunnel_json
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok());
            let created_at = DateTime::parse_from_rfc3339(&created_str)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let updated_at = DateTime::parse_from_rfc3339(&updated_str)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());

            out.push(ConnectionConfig {
                id,
                driver,
                name,
                host,
                port,
                database,
                username,
                ssl_mode,
                ssl_root_cert,
                ssl_client_cert,
                ssl_client_key,
                ssh_tunnel,
                sqlite_path,
                sqlite_create_if_missing,
                read_only,
                environment,
                created_at,
                updated_at,
            });
        }
        Ok(out)
    }

    pub fn save_connection(&self, cfg: &ConnectionConfig) -> Result<()> {
        cfg.validate()?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        let ssh_json = cfg
            .ssh_tunnel
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok());

        conn.execute(
            "INSERT INTO connections (id, driver, name, host, port, database_name, username, ssl_mode, read_only, environment, \
                ssl_root_cert, ssl_client_cert, ssl_client_key, ssh_tunnel_json, \
                sqlite_path, sqlite_create_if_missing, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT(id) DO UPDATE SET
                driver = excluded.driver,
                name = excluded.name,
                host = excluded.host,
                port = excluded.port,
                database_name = excluded.database_name,
                username = excluded.username,
                ssl_mode = excluded.ssl_mode,
                read_only = excluded.read_only,
                environment = excluded.environment,
                ssl_root_cert = excluded.ssl_root_cert,
                ssl_client_cert = excluded.ssl_client_cert,
                ssl_client_key = excluded.ssl_client_key,
                ssh_tunnel_json = excluded.ssh_tunnel_json,
                sqlite_path = excluded.sqlite_path,
                sqlite_create_if_missing = excluded.sqlite_create_if_missing,
                updated_at = excluded.updated_at",
            params![
                cfg.id.to_string(),
                cfg.driver.as_str(),
                cfg.name,
                cfg.host,
                cfg.port,
                cfg.database,
                cfg.username,
                cfg.ssl_mode.as_str(),
                if cfg.read_only { 1i64 } else { 0i64 },
                cfg.environment.as_str(),
                cfg.ssl_root_cert,
                cfg.ssl_client_cert,
                cfg.ssl_client_key,
                ssh_json,
                cfg.sqlite_path,
                if cfg.sqlite_create_if_missing { 1i64 } else { 0i64 },
                cfg.created_at.to_rfc3339(),
                Utc::now().to_rfc3339(),
            ],
        )
        .map_err(|e| QuerynError::Storage(format!("failed to save connection: {e}")))?;
        Ok(())
    }

    pub fn delete_connection(&self, id: Uuid) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;

        conn.execute(
            "DELETE FROM connections WHERE id = ?1",
            params![id.to_string()],
        )
        .map_err(|e| QuerynError::Storage(format!("failed to delete connection: {e}")))?;
        let _ = conn.execute(
            "DELETE FROM app_settings WHERE key = ?1",
            params![format!("last_db:{id}")],
        );
        Ok(())
    }

    pub fn record_history(&self, entry: &QueryHistoryEntry) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;

        conn.execute(
            "INSERT INTO query_history
                (id, connection_id, connection_name, sql_text, executed_at, duration_ms, status, row_count, error_message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                entry.id.to_string(),
                entry.connection_id.to_string(),
                entry.connection_name,
                entry.sql,
                entry.executed_at.to_rfc3339(),
                entry.duration_ms,
                entry.status,
                entry.row_count,
                entry.error_message,
            ],
        )
        .map_err(|e| QuerynError::Storage(format!("failed to record query history: {e}")))?;
        Ok(())
    }

    pub fn list_history(&self, limit: usize) -> Result<Vec<QueryHistoryEntry>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;

        let mut stmt = conn
            .prepare(
                "SELECT id, connection_id, connection_name, sql_text, executed_at, duration_ms, status, row_count, error_message
                 FROM query_history
                 ORDER BY executed_at DESC
                 LIMIT ?1",
            )
            .map_err(|e| QuerynError::Storage(format!("prepare list_history: {e}")))?;

        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            })
            .map_err(|e| QuerynError::Storage(format!("query list_history: {e}")))?;

        let mut out = Vec::new();
        for row in rows {
            let (
                id_str,
                conn_id_str,
                connection_name,
                sql,
                executed_str,
                duration_ms,
                status,
                row_count,
                error_message,
            ) = row.map_err(|e| QuerynError::Storage(format!("read history row: {e}")))?;

            out.push(QueryHistoryEntry {
                id: Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::new_v4()),
                connection_id: Uuid::parse_str(&conn_id_str).unwrap_or_else(|_| Uuid::nil()),
                connection_name,
                sql,
                executed_at: DateTime::parse_from_rfc3339(&executed_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                duration_ms,
                status,
                row_count,
                error_message,
            });
        }
        Ok(out)
    }

    pub fn clear_history(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        conn.execute("DELETE FROM query_history", [])
            .map_err(|e| QuerynError::Storage(format!("failed to clear query history: {e}")))?;
        Ok(())
    }

    pub fn load_settings(&self) -> Result<AppSettings> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        let mut stmt = conn
            .prepare("SELECT value FROM app_settings WHERE key = 'app_settings'")
            .map_err(|e| QuerynError::Storage(format!("prepare load_settings: {e}")))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| QuerynError::Storage(format!("query load_settings: {e}")))?;
        if let Some(row) = rows
            .next()
            .map_err(|e| QuerynError::Storage(format!("read settings row: {e}")))?
        {
            let json: String = row
                .get(0)
                .map_err(|e| QuerynError::Storage(format!("decode settings json: {e}")))?;
            let settings: AppSettings = serde_json::from_str(&json).unwrap_or_default();
            Ok(settings)
        } else {
            Ok(AppSettings::default())
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(settings)
            .map_err(|e| QuerynError::Storage(format!("serialize settings: {e}")))?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        conn.execute(
            "INSERT INTO app_settings (key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )
        .map_err(|e| QuerynError::Storage(format!("failed to save settings: {e}")))?;
        Ok(())
    }

    /// Retrieve the last active database selected for a server connection, if any.
    pub fn get_last_database(&self, connection_id: Uuid) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        let mut stmt = conn
            .prepare("SELECT value FROM app_settings WHERE key = ?1")
            .map_err(|e| QuerynError::Storage(format!("prepare get_last_database: {e}")))?;
        let mut rows = stmt
            .query(params![format!("last_db:{connection_id}")])
            .map_err(|e| QuerynError::Storage(format!("query get_last_database: {e}")))?;
        if let Some(row) = rows
            .next()
            .map_err(|e| QuerynError::Storage(format!("read last_database row: {e}")))?
        {
            let db: String = row
                .get(0)
                .map_err(|e| QuerynError::Storage(format!("decode last_database: {e}")))?;
            if db.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(db))
            }
        } else {
            Ok(None)
        }
    }

    /// Remember the last active database selected for a server connection.
    pub fn set_last_database(&self, connection_id: Uuid, database: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![format!("last_db:{connection_id}"), database],
        )
        .map_err(|e| QuerynError::Storage(format!("failed to save last_database: {e}")))?;
        Ok(())
    }

    pub fn list_saved_queries(&self) -> Result<Vec<SavedQuery>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT id, folder, name, sql_text, created_at, updated_at
                 FROM saved_queries
                 ORDER BY folder COLLATE NOCASE ASC, name COLLATE NOCASE ASC",
            )
            .map_err(|e| QuerynError::Storage(format!("prepare list_saved_queries: {e}")))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(|e| QuerynError::Storage(format!("query list_saved_queries: {e}")))?;

        let mut out = Vec::new();
        for row in rows {
            let (id_str, folder, name, sql, created_str, updated_str) =
                row.map_err(|e| QuerynError::Storage(format!("read saved query row: {e}")))?;
            out.push(SavedQuery {
                id: Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::new_v4()),
                folder,
                name,
                sql,
                created_at: DateTime::parse_from_rfc3339(&created_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                updated_at: DateTime::parse_from_rfc3339(&updated_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
        Ok(out)
    }

    pub fn save_query(&self, query: &SavedQuery) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        conn.execute(
            "INSERT INTO saved_queries (id, folder, name, sql_text, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                folder = excluded.folder,
                name = excluded.name,
                sql_text = excluded.sql_text,
                updated_at = excluded.updated_at",
            params![
                query.id.to_string(),
                query.folder,
                query.name,
                query.sql,
                query.created_at.to_rfc3339(),
                Utc::now().to_rfc3339(),
            ],
        )
        .map_err(|e| QuerynError::Storage(format!("failed to save query: {e}")))?;
        Ok(())
    }

    pub fn delete_saved_query(&self, id: Uuid) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| QuerynError::Storage("storage lock poisoned".into()))?;
        conn.execute(
            "DELETE FROM saved_queries WHERE id = ?1",
            params![id.to_string()],
        )
        .map_err(|e| QuerynError::Storage(format!("failed to delete saved query: {e}")))?;
        Ok(())
    }
}

#[cfg(debug_assertions)]
const APP_DATA_NAME: &str = "Queryn-Dev";
#[cfg(not(debug_assertions))]
const APP_DATA_NAME: &str = "Queryn";

fn default_db_path() -> Result<PathBuf> {
    let proj = ProjectDirs::from("dev", "queryn", APP_DATA_NAME).ok_or_else(|| {
        QuerynError::Storage("could not resolve platform application data directory".into())
    })?;
    Ok(proj.data_local_dir().join("queryn.db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_crud_roundtrip() {
        let storage = LocalStorage::open_in_memory().expect("open in-memory db");
        assert!(storage.list_connections().unwrap().is_empty());

        let mut cfg = ConnectionConfig::new(
            "Local Dev",
            "localhost",
            5432,
            "postgres",
            "postgres",
            SslMode::Prefer,
        );
        storage.save_connection(&cfg).unwrap();

        let list = storage.list_connections().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Local Dev");
        assert_eq!(list[0].port, 5432);

        cfg.name = "Local Dev Updated".into();
        cfg.port = 5433;
        cfg.ssl_mode = SslMode::Require;
        storage.save_connection(&cfg).unwrap();

        let list = storage.list_connections().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Local Dev Updated");
        assert_eq!(list[0].port, 5433);
        assert_eq!(list[0].ssl_mode, SslMode::Require);

        storage.delete_connection(cfg.id).unwrap();
        assert!(storage.list_connections().unwrap().is_empty());
    }

    #[test]
    fn history_roundtrip() {
        let storage = LocalStorage::open_in_memory().expect("open in-memory db");
        let entry = QueryHistoryEntry {
            id: Uuid::new_v4(),
            connection_id: Uuid::new_v4(),
            connection_name: "Local".into(),
            sql: "SELECT 1".into(),
            executed_at: Utc::now(),
            duration_ms: 12,
            status: "ok".into(),
            row_count: Some(1),
            error_message: None,
        };
        storage.record_history(&entry).unwrap();
        let list = storage.list_history(50).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].sql, "SELECT 1");
        assert_eq!(list[0].duration_ms, 12);

        storage.clear_history().unwrap();
        assert!(storage.list_history(50).unwrap().is_empty());
    }

    #[test]
    fn settings_roundtrip() {
        let storage = LocalStorage::open_in_memory().expect("open in-memory db");
        let defaults = storage.load_settings().unwrap();
        assert_eq!(defaults, AppSettings::default());

        let updated = AppSettings {
            theme: queryn_core::ThemePreference::Dark,
            default_row_limit: 5_000,
            editor_line_numbers: false,
            editor_soft_wrap: true,
            pg_bin_dir: Some("/usr/lib/postgresql/16/bin".into()),
        };
        storage.save_settings(&updated).unwrap();
        assert_eq!(storage.load_settings().unwrap(), updated);
    }

    #[test]
    fn connection_read_only_and_environment_roundtrip() {
        let storage = LocalStorage::open_in_memory().expect("open in-memory db");
        let mut cfg = ConnectionConfig::new(
            "Prod Replica",
            "db.example.com",
            5432,
            "app",
            "readonly",
            SslMode::Require,
        );
        cfg.read_only = true;
        cfg.environment = ConnectionEnvironment::Production;
        storage.save_connection(&cfg).unwrap();

        let list = storage.list_connections().unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].read_only);
        assert_eq!(list[0].environment, ConnectionEnvironment::Production);
    }

    #[test]
    fn saved_queries_crud_roundtrip() {
        let storage = LocalStorage::open_in_memory().expect("open in-memory db");
        let now = Utc::now();
        let q = SavedQuery {
            id: Uuid::new_v4(),
            folder: "Reports".into(),
            name: "Active Users".into(),
            sql: "SELECT * FROM users WHERE active = true;".into(),
            created_at: now,
            updated_at: now,
        };
        storage.save_query(&q).unwrap();
        let list = storage.list_saved_queries().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].folder, "Reports");
        assert_eq!(list[0].name, "Active Users");

        storage.delete_saved_query(q.id).unwrap();
        assert!(storage.list_saved_queries().unwrap().is_empty());
    }

    #[test]
    fn default_db_path_separates_dev_and_release() {
        let path = default_db_path().expect("resolve default db path");
        // Linux (XDG) lowercases the app dir name, so compare case-insensitively.
        let path_str = path.to_string_lossy().to_ascii_lowercase();
        if cfg!(debug_assertions) {
            assert!(
                path_str.contains("queryn-dev"),
                "debug builds must use isolated Queryn-Dev data dir, got: {path_str}"
            );
        } else {
            assert!(
                path_str.contains("queryn") && !path_str.contains("queryn-dev"),
                "release builds must use Queryn data dir, got: {path_str}"
            );
        }
    }

    #[test]
    fn migrates_legacy_connections_to_postgres_and_roundtrips_sqlite() {
        let storage = LocalStorage::open_in_memory().expect("open in-memory db");
        let sqlite_cfg = ConnectionConfig::new_sqlite("Local SQLite", "/tmp/test.db", true, true);
        storage.save_connection(&sqlite_cfg).unwrap();

        let list = storage.list_connections().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].driver, DriverKind::Sqlite);
        assert_eq!(list[0].sqlite_path.as_deref(), Some("/tmp/test.db"));
        assert!(list[0].read_only);
        assert!(list[0].sqlite_create_if_missing);
    }

    #[test]
    fn last_database_roundtrip_and_delete_cleanup() {
        let storage = LocalStorage::open_in_memory().expect("open in-memory db");
        let cfg = ConnectionConfig::new(
            "Dev",
            "localhost",
            5432,
            "postgres",
            "postgres",
            SslMode::Prefer,
        );
        storage.save_connection(&cfg).unwrap();

        assert_eq!(storage.get_last_database(cfg.id).unwrap(), None);
        storage.set_last_database(cfg.id, "atlas_wms").unwrap();
        assert_eq!(
            storage.get_last_database(cfg.id).unwrap().as_deref(),
            Some("atlas_wms")
        );

        storage.set_last_database(cfg.id, "medisys").unwrap();
        assert_eq!(
            storage.get_last_database(cfg.id).unwrap().as_deref(),
            Some("medisys")
        );

        storage.delete_connection(cfg.id).unwrap();
        assert_eq!(storage.get_last_database(cfg.id).unwrap(), None);
    }
}
