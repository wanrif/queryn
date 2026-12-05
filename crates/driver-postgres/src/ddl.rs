//! Transaction-aware DDL execution helpers and SQL classification.

use queryn_core::{QuerynError, Result};
use sqlparser::ast::Statement;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

use crate::{PgConnection, format_pg_error};

/// Return `true` if `sql` contains a statement that PostgreSQL forbids inside a transaction block
/// (e.g. `CREATE DATABASE`, `DROP DATABASE`, `CREATE INDEX CONCURRENTLY`, `DROP INDEX CONCURRENTLY`,
/// `REINDEX ... CONCURRENTLY`, `VACUUM`).
pub fn cannot_run_in_transaction(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    let normalized: String = upper.split_whitespace().collect::<Vec<_>>().join(" ");

    normalized.contains("CREATE DATABASE")
        || normalized.contains("DROP DATABASE")
        || normalized.contains("CONCURRENTLY")
        || normalized.starts_with("VACUUM")
        || normalized.contains("; VACUUM")
        || normalized.contains("ALTER SYSTEM")
}

/// Return `true` if `sql` contains a DDL statement that alters database/schema/table/index/view
/// structure, so the UI can automatically refresh the schema browser tree after execution.
pub fn is_ddl_statement(sql: &str) -> bool {
    let dialect = PostgreSqlDialect {};
    let Ok(stmts) = Parser::parse_sql(&dialect, sql) else {
        // Fallback keyword check for PostgreSQL-specific DDL syntax sqlparser may not parse.
        let upper = sql.trim_start().to_ascii_uppercase();
        return upper.starts_with("CREATE ")
            || upper.starts_with("ALTER ")
            || upper.starts_with("DROP ")
            || upper.starts_with("REFRESH MATERIALIZED VIEW");
    };
    stmts.iter().any(|stmt| {
        matches!(
            stmt,
            Statement::CreateTable(_)
                | Statement::CreateView(_)
                | Statement::CreateIndex(_)
                | Statement::CreateSchema { .. }
                | Statement::CreateDatabase { .. }
                | Statement::CreateFunction(_)
                | Statement::CreateType { .. }
                | Statement::CreateSequence { .. }
                | Statement::CreateTrigger(_)
                | Statement::AlterTable(_)
                | Statement::AlterIndex { .. }
                | Statement::AlterView { .. }
                | Statement::Drop { .. }
                | Statement::DropFunction(_)
                | Statement::DropTrigger(_)
        )
    })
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

impl PgConnection {
    /// Execute one or more DDL statements, wrapping multi-statement scripts in a transaction
    /// (`BEGIN` ... `COMMIT`) whenever PostgreSQL allows it, and running non-transactional
    /// statements (`DROP DATABASE`, `CREATE INDEX CONCURRENTLY`, `VACUUM`, etc.) standalone.
    pub async fn execute_ddl_script(&self, statements: &[String]) -> Result<()> {
        let non_empty: Vec<&str> = statements
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if non_empty.is_empty() {
            return Ok(());
        }

        let must_run_standalone = non_empty.iter().any(|s| cannot_run_in_transaction(s));

        if must_run_standalone || non_empty.len() == 1 {
            for stmt in non_empty {
                self.client()
                    .batch_execute(stmt)
                    .await
                    .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
            }
            return Ok(());
        }

        self.client()
            .batch_execute("BEGIN;")
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        for stmt in non_empty {
            if let Err(err) = self.client().batch_execute(stmt).await {
                let _ = self.client().batch_execute("ROLLBACK;").await;
                return Err(QuerynError::Query(format_pg_error(&err)));
            }
        }

        self.client()
            .batch_execute("COMMIT;")
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_non_transactional_statements() {
        assert!(cannot_run_in_transaction("DROP DATABASE \"foo\";"));
        assert!(cannot_run_in_transaction(
            "CREATE DATABASE \"bar\" ENCODING 'UTF8';"
        ));
        assert!(cannot_run_in_transaction(
            "CREATE INDEX CONCURRENTLY idx_a ON public.t (a);"
        ));
        assert!(cannot_run_in_transaction("VACUUM ANALYZE public.t;"));

        assert!(!cannot_run_in_transaction(
            "CREATE TABLE public.t (id int);"
        ));
        assert!(!cannot_run_in_transaction(
            "ALTER TABLE public.t ADD COLUMN x text;"
        ));
        assert!(!cannot_run_in_transaction(
            "CREATE INDEX idx_a ON public.t (a);"
        ));
    }

    #[test]
    fn detects_ddl_statements_for_tree_refresh() {
        assert!(is_ddl_statement("CREATE TABLE public.t (id int);"));
        assert!(is_ddl_statement("ALTER TABLE public.t RENAME TO t2;"));
        assert!(is_ddl_statement("DROP VIEW public.v;"));
        assert!(is_ddl_statement("CREATE INDEX idx_x ON public.t (x);"));
        assert!(!is_ddl_statement("SELECT * FROM public.t;"));
        assert!(!is_ddl_statement("INSERT INTO public.t VALUES (1);"));
    }

    #[test]
    fn validates_default_expressions_safely() {
        assert!(validate_default_expression("now()").is_ok());
        assert!(validate_default_expression("'active'::text").is_ok());
        assert!(validate_default_expression("0; DROP TABLE users").is_err());
        assert!(validate_default_expression("1 -- comment").is_err());
    }
}
