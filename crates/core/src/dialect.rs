//! Per-driver SQL dialect helpers: identifier/literal quoting, placeholder syntax,
//! `sqlparser` dialect selection, and dialect-aware DDL builders.

use serde::{Deserialize, Serialize};
use sqlparser::dialect::{Dialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect};

use crate::DriverKind;

/// SQL parser / quoting dialect family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SqlDialectKind {
    #[default]
    PostgreSql,
    Sqlite,
    MySql,
}

impl From<DriverKind> for SqlDialectKind {
    fn from(kind: DriverKind) -> Self {
        match kind {
            DriverKind::Postgres => Self::PostgreSql,
            DriverKind::Sqlite => Self::Sqlite,
            DriverKind::MySql => Self::MySql,
        }
    }
}

/// Dialect helper providing safe identifier quoting, literal quoting, parameter placeholders,
/// and dialect-aware DDL generation without raw string concatenation of user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverDialect {
    kind: SqlDialectKind,
}

impl DriverDialect {
    pub const fn new(kind: SqlDialectKind) -> Self {
        Self { kind }
    }

    pub const fn postgres() -> Self {
        Self::new(SqlDialectKind::PostgreSql)
    }

    pub const fn sqlite() -> Self {
        Self::new(SqlDialectKind::Sqlite)
    }

    pub const fn mysql() -> Self {
        Self::new(SqlDialectKind::MySql)
    }

    pub const fn kind(&self) -> SqlDialectKind {
        self.kind
    }

    /// Return the corresponding `sqlparser` dialect.
    pub fn sqlparser_dialect(&self) -> Box<dyn Dialect> {
        match self.kind {
            SqlDialectKind::PostgreSql => Box::new(PostgreSqlDialect {}),
            SqlDialectKind::Sqlite => Box::new(SQLiteDialect {}),
            SqlDialectKind::MySql => Box::new(MySqlDialect {}),
        }
    }

    /// Quote a SQL identifier safely for this dialect (`"..."` for Postgres/SQLite, `` `...` `` for MySQL).
    pub fn quote_ident(&self, ident: &str) -> String {
        match self.kind {
            SqlDialectKind::PostgreSql | SqlDialectKind::Sqlite => {
                format!("\"{}\"", ident.replace('"', "\"\""))
            }
            SqlDialectKind::MySql => {
                format!("`{}`", ident.replace('`', "``"))
            }
        }
    }

    /// Quote a qualified object name (`schema.name`), omitting schema when empty.
    pub fn quote_qualified(&self, schema: &str, name: &str) -> String {
        let s = schema.trim();
        if s.is_empty() {
            self.quote_ident(name)
        } else {
            format!("{}.{}", self.quote_ident(s), self.quote_ident(name))
        }
    }

    /// Quote a SQL string literal safely (`'...'` with single-quote escaping).
    pub fn quote_literal(&self, value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    /// Format a 1-based positional parameter placeholder (`$1` for Postgres, `?` for SQLite/MySQL).
    pub fn placeholder(&self, one_based_index: usize) -> String {
        match self.kind {
            SqlDialectKind::PostgreSql => format!("${one_based_index}"),
            SqlDialectKind::Sqlite | SqlDialectKind::MySql => "?".to_string(),
        }
    }

    // -- Dialect-aware DDL builders --

    pub fn ddl_create_database(
        &self,
        name: &str,
        owner: Option<&str>,
        encoding: Option<&str>,
        template: Option<&str>,
    ) -> String {
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let mut sql = format!("CREATE DATABASE {}", self.quote_ident(name));
                let mut opts = Vec::new();
                if let Some(o) = owner.map(str::trim).filter(|s| !s.is_empty()) {
                    opts.push(format!("OWNER = {}", self.quote_ident(o)));
                }
                if let Some(e) = encoding.map(str::trim).filter(|s| !s.is_empty()) {
                    opts.push(format!("ENCODING = {}", self.quote_literal(e)));
                }
                if let Some(t) = template.map(str::trim).filter(|s| !s.is_empty()) {
                    opts.push(format!("TEMPLATE = {}", self.quote_ident(t)));
                }
                if !opts.is_empty() {
                    sql.push_str(" WITH ");
                    sql.push_str(&opts.join(" "));
                }
                sql.push(';');
                sql
            }
            SqlDialectKind::MySql => {
                let mut sql = format!("CREATE DATABASE {}", self.quote_ident(name));
                if let Some(e) = encoding.map(str::trim).filter(|s| !s.is_empty()) {
                    sql.push_str(&format!(" CHARACTER SET {}", e));
                }
                sql.push(';');
                sql
            }
            SqlDialectKind::Sqlite => {
                format!(
                    "-- SQLite databases are files; create a new .db file instead of CREATE DATABASE {}",
                    self.quote_ident(name)
                )
            }
        }
    }

    pub fn ddl_drop_database(&self, database: &str, force: bool) -> String {
        match self.kind {
            SqlDialectKind::PostgreSql => {
                if force {
                    format!("DROP DATABASE {} WITH (FORCE);", self.quote_ident(database))
                } else {
                    format!("DROP DATABASE {};", self.quote_ident(database))
                }
            }
            SqlDialectKind::MySql => {
                format!("DROP DATABASE {};", self.quote_ident(database))
            }
            SqlDialectKind::Sqlite => {
                format!(
                    "-- SQLite does not support DROP DATABASE {}",
                    self.quote_ident(database)
                )
            }
        }
    }

    pub fn ddl_create_schema(&self, schema: &str) -> String {
        format!("CREATE SCHEMA {};", self.quote_ident(schema))
    }

    pub fn ddl_drop_schema(&self, schema: &str, cascade: bool) -> String {
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let mode = if cascade { "CASCADE" } else { "RESTRICT" };
                format!("DROP SCHEMA {} {mode};", self.quote_ident(schema))
            }
            SqlDialectKind::MySql => format!("DROP SCHEMA {};", self.quote_ident(schema)),
            SqlDialectKind::Sqlite => format!("DETACH DATABASE {};", self.quote_ident(schema)),
        }
    }

    pub fn ddl_drop_relation(
        &self,
        schema: &str,
        name: &str,
        sql_kind: &str,
        cascade: bool,
    ) -> String {
        let qual = self.quote_qualified(schema, name);
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let mode = if cascade { "CASCADE" } else { "RESTRICT" };
                format!("DROP {sql_kind} {qual} {mode};")
            }
            SqlDialectKind::Sqlite | SqlDialectKind::MySql => {
                format!("DROP {sql_kind} {qual};")
            }
        }
    }

    pub fn ddl_drop_index(
        &self,
        schema: &str,
        name: &str,
        table: Option<&str>,
        cascade: bool,
    ) -> String {
        let qual = self.quote_qualified(schema, name);
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let mode = if cascade { "CASCADE" } else { "RESTRICT" };
                format!("DROP INDEX {qual} {mode};")
            }
            SqlDialectKind::Sqlite => format!("DROP INDEX {qual};"),
            SqlDialectKind::MySql => {
                if let Some(tbl) = table {
                    format!(
                        "DROP INDEX {} ON {};",
                        self.quote_ident(name),
                        self.quote_qualified(schema, tbl)
                    )
                } else {
                    format!("DROP INDEX {qual};")
                }
            }
        }
    }

    pub fn ddl_truncate_table(
        &self,
        schema: &str,
        table: &str,
        restart_identity: bool,
        cascade: bool,
    ) -> String {
        let qual = self.quote_qualified(schema, table);
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let id_opt = if restart_identity {
                    " RESTART IDENTITY"
                } else {
                    ""
                };
                let mode = if cascade { "CASCADE" } else { "RESTRICT" };
                format!("TRUNCATE TABLE {qual}{id_opt} {mode};")
            }
            SqlDialectKind::MySql => format!("TRUNCATE TABLE {qual};"),
            SqlDialectKind::Sqlite => {
                if restart_identity {
                    format!(
                        "DELETE FROM {qual};\nDELETE FROM sqlite_sequence WHERE name = {};",
                        self.quote_literal(table)
                    )
                } else {
                    format!("DELETE FROM {qual};")
                }
            }
        }
    }

    pub fn ddl_truncate_tables(
        &self,
        schema: &str,
        tables: &[String],
        restart_identity: bool,
        cascade: bool,
    ) -> String {
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let list = tables
                    .iter()
                    .map(|t| self.quote_qualified(schema, t))
                    .collect::<Vec<_>>()
                    .join(", ");
                let id_opt = if restart_identity {
                    " RESTART IDENTITY"
                } else {
                    ""
                };
                let mode = if cascade { "CASCADE" } else { "RESTRICT" };
                format!("TRUNCATE TABLE {list}{id_opt} {mode};")
            }
            SqlDialectKind::MySql | SqlDialectKind::Sqlite => tables
                .iter()
                .map(|t| self.ddl_truncate_table(schema, t, restart_identity, cascade))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    pub fn ddl_rename_table(&self, schema: &str, table: &str, new_name: &str) -> String {
        let qual = self.quote_qualified(schema, table);
        match self.kind {
            SqlDialectKind::PostgreSql | SqlDialectKind::Sqlite => {
                format!(
                    "ALTER TABLE {qual} RENAME TO {};",
                    self.quote_ident(new_name)
                )
            }
            SqlDialectKind::MySql => {
                format!(
                    "RENAME TABLE {qual} TO {};",
                    self.quote_qualified(schema, new_name)
                )
            }
        }
    }

    pub fn ddl_duplicate_table(
        &self,
        schema: &str,
        table: &str,
        new_name: &str,
        copy_data: bool,
    ) -> Vec<String> {
        let src = self.quote_qualified(schema, table);
        let dst = self.quote_qualified(schema, new_name);
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let mut stmts = vec![format!("CREATE TABLE {dst} (LIKE {src} INCLUDING ALL);")];
                if copy_data {
                    stmts.push(format!("INSERT INTO {dst} SELECT * FROM {src};"));
                }
                stmts
            }
            SqlDialectKind::MySql => {
                let mut stmts = vec![format!("CREATE TABLE {dst} LIKE {src};")];
                if copy_data {
                    stmts.push(format!("INSERT INTO {dst} SELECT * FROM {src};"));
                }
                stmts
            }
            SqlDialectKind::Sqlite => {
                if copy_data {
                    vec![format!("CREATE TABLE {dst} AS SELECT * FROM {src};")]
                } else {
                    vec![format!(
                        "CREATE TABLE {dst} AS SELECT * FROM {src} WHERE 0;"
                    )]
                }
            }
        }
    }

    pub fn ddl_add_column(
        &self,
        schema: &str,
        table: &str,
        col_name: &str,
        data_type: &str,
        not_null: bool,
        default_expr: Option<&str>,
    ) -> String {
        let qual = self.quote_qualified(schema, table);
        let mut sql = format!(
            "ALTER TABLE {qual} ADD COLUMN {} {}",
            self.quote_ident(col_name),
            data_type.trim()
        );
        if not_null {
            sql.push_str(" NOT NULL");
        }
        if let Some(def) = default_expr.map(str::trim).filter(|s| !s.is_empty()) {
            sql.push_str(&format!(" DEFAULT {def}"));
        }
        sql.push(';');
        sql
    }

    pub fn ddl_drop_column(
        &self,
        schema: &str,
        table: &str,
        col_name: &str,
        cascade: bool,
    ) -> String {
        let qual = self.quote_qualified(schema, table);
        match self.kind {
            SqlDialectKind::PostgreSql => {
                let mode = if cascade { "CASCADE" } else { "RESTRICT" };
                format!(
                    "ALTER TABLE {qual} DROP COLUMN {} {mode};",
                    self.quote_ident(col_name)
                )
            }
            SqlDialectKind::Sqlite | SqlDialectKind::MySql => {
                format!(
                    "ALTER TABLE {qual} DROP COLUMN {};",
                    self.quote_ident(col_name)
                )
            }
        }
    }

    pub fn ddl_rename_column(
        &self,
        schema: &str,
        table: &str,
        old_name: &str,
        new_name: &str,
    ) -> String {
        let qual = self.quote_qualified(schema, table);
        format!(
            "ALTER TABLE {qual} RENAME COLUMN {} TO {};",
            self.quote_ident(old_name),
            self.quote_ident(new_name)
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ddl_create_index(
        &self,
        schema: &str,
        table: &str,
        index_name: &str,
        columns: &[String],
        unique: bool,
        concurrently: bool,
        method: Option<&str>,
        where_clause: Option<&str>,
    ) -> String {
        let unique_kw = if unique { "UNIQUE " } else { "" };
        let conc_kw = if concurrently && self.kind == SqlDialectKind::PostgreSql {
            "CONCURRENTLY "
        } else {
            ""
        };
        let cols = columns
            .iter()
            .map(|c| self.quote_ident(c.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        let (idx_ident, target_table) = match self.kind {
            SqlDialectKind::Sqlite if !schema.trim().is_empty() => (
                self.quote_qualified(schema, index_name),
                self.quote_ident(table),
            ),
            _ => (
                self.quote_ident(index_name),
                self.quote_qualified(schema, table),
            ),
        };
        let method_clause = match (self.kind, method.map(str::trim).filter(|s| !s.is_empty())) {
            (SqlDialectKind::PostgreSql, Some(m)) => format!(" USING {m}"),
            _ => String::new(),
        };
        let where_sql = match (
            self.kind,
            where_clause.map(str::trim).filter(|s| !s.is_empty()),
        ) {
            (SqlDialectKind::PostgreSql | SqlDialectKind::Sqlite, Some(w)) => {
                format!(" WHERE {w}")
            }
            _ => String::new(),
        };
        format!(
            "CREATE {unique_kw}INDEX {conc_kw}{idx_ident} ON {target_table}{method_clause} ({cols}){where_sql};"
        )
    }
}

/// Validate a column `DEFAULT` expression entered in a DDL modal to prevent stacked-statement
/// injection (`;`, `--`, `/*`).
pub fn validate_default_expression(expr: &str) -> std::result::Result<(), String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.contains(';') || trimmed.contains("--") || trimmed.contains("/*") {
        return Err("Default expression cannot contain ';', '--', or '/*'.".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_identifiers_and_placeholders_per_dialect() {
        let pg = DriverDialect::postgres();
        let sq = DriverDialect::sqlite();
        let my = DriverDialect::mysql();

        assert_eq!(pg.quote_ident("my\"tbl"), "\"my\"\"tbl\"");
        assert_eq!(sq.quote_ident("my\"tbl"), "\"my\"\"tbl\"");
        assert_eq!(my.quote_ident("my`tbl"), "`my``tbl`");

        assert_eq!(pg.placeholder(2), "$2");
        assert_eq!(sq.placeholder(2), "?");
        assert_eq!(my.placeholder(2), "?");
    }

    #[test]
    fn truncate_ddl_uses_delete_for_sqlite_and_backticks_for_mysql() {
        let pg = DriverDialect::postgres();
        let sq = DriverDialect::sqlite();
        let my = DriverDialect::mysql();

        assert_eq!(
            pg.ddl_truncate_table("public", "users", true, true),
            "TRUNCATE TABLE \"public\".\"users\" RESTART IDENTITY CASCADE;"
        );
        assert_eq!(
            my.ddl_truncate_table("app", "users", false, false),
            "TRUNCATE TABLE `app`.`users`;"
        );
        assert_eq!(
            sq.ddl_truncate_table("main", "users", false, false),
            "DELETE FROM \"main\".\"users\";"
        );
        assert!(
            sq.ddl_truncate_table("main", "users", true, false)
                .contains("sqlite_sequence")
        );
    }

    #[test]
    fn validates_default_expressions_safely() {
        assert!(validate_default_expression("now()").is_ok());
        assert!(validate_default_expression("0").is_ok());
        assert!(validate_default_expression("0; DROP TABLE users").is_err());
        assert!(validate_default_expression("1 -- comment").is_err());
    }
}
