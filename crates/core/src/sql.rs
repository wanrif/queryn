use sqlparser::ast::Statement;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

/// A SQL statement slice extracted from an editor buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlStatement {
    pub text: String,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// Split a SQL script into individual non-empty statements using `sqlparser`'s
/// PostgreSQL lexer so semicolons inside strings, dollar-quoted blocks, or comments
/// are never mistakenly treated as statement boundaries.
pub fn split_statements(sql: &str) -> Vec<SqlStatement> {
    let dialect = PostgreSqlDialect {};
    let Ok(tokens) = Tokenizer::new(&dialect, sql).tokenize_with_location() else {
        let trimmed = sql.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        return vec![SqlStatement {
            text: trimmed.to_string(),
            start_byte: 0,
            end_byte: sql.len(),
        }];
    };

    // Precompute line-start byte offsets (1-based line numbers from sqlparser Location).
    let mut line_starts = vec![0usize];
    for (idx, b) in sql.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }

    let loc_to_byte = |line: u64, col: u64| -> usize {
        let line_idx = (line.saturating_sub(1) as usize).min(line_starts.len().saturating_sub(1));
        let start = line_starts[line_idx];
        let slice = &sql[start..];
        let char_offset = col.saturating_sub(1) as usize;
        slice
            .char_indices()
            .nth(char_offset)
            .map(|(b, _)| start + b)
            .unwrap_or(sql.len())
    };

    let mut statements = Vec::new();
    let mut stmt_start = 0usize;

    for tok in tokens {
        if matches!(tok.token, Token::SemiColon) {
            let semi_byte = loc_to_byte(tok.span.start.line, tok.span.start.column);
            if semi_byte >= stmt_start && semi_byte <= sql.len() {
                let raw = &sql[stmt_start..semi_byte];
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    statements.push(SqlStatement {
                        text: trimmed.to_string(),
                        start_byte: stmt_start,
                        end_byte: semi_byte,
                    });
                }
                stmt_start = (semi_byte + 1).min(sql.len());
            }
        }
    }

    if stmt_start < sql.len() {
        let raw = &sql[stmt_start..];
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            statements.push(SqlStatement {
                text: trimmed.to_string(),
                start_byte: stmt_start,
                end_byte: sql.len(),
            });
        }
    }

    statements
}

/// Choose the SQL to execute based on selection and cursor byte offset:
/// 1. If `selected` is non-empty, run `selected`.
/// 2. Otherwise, find the statement containing `cursor_byte` (or the nearest preceding statement).
/// 3. Fall back to the full trimmed SQL.
pub fn extract_executable_sql(
    sql: &str,
    selected: Option<&str>,
    cursor_byte: usize,
) -> Option<String> {
    if let Some(sel) = selected {
        let trimmed = sel.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    let stmts = split_statements(sql);
    if stmts.is_empty() {
        return None;
    }
    if stmts.len() == 1 {
        return Some(stmts[0].text.clone());
    }

    // Exact match: cursor is inside statement bounds (inclusive of trailing semicolon).
    for stmt in &stmts {
        if cursor_byte >= stmt.start_byte && cursor_byte <= stmt.end_byte + 1 {
            return Some(stmt.text.clone());
        }
    }

    // Otherwise pick the last statement starting before the cursor, or the first statement.
    stmts
        .iter()
        .rev()
        .find(|s| s.start_byte <= cursor_byte)
        .or_else(|| stmts.first())
        .map(|s| s.text.clone())
}

/// Return `true` only if `sql` parses cleanly and every statement is strictly read-only
/// (e.g., `SELECT`, `VALUES`, `SHOW`, or `EXPLAIN` without `ANALYZE`).
///
/// Unparseable or mutating statements return `false` conservatively so read-only connections
/// never allow writes or DDL to slip through.
pub fn is_read_only_sql(sql: &str) -> bool {
    let dialect = PostgreSqlDialect {};
    let Ok(stmts) = Parser::parse_sql(&dialect, sql) else {
        return false;
    };
    if stmts.is_empty() {
        return true;
    }
    stmts.iter().all(is_read_only_statement)
}

fn is_read_only_statement(stmt: &Statement) -> bool {
    match stmt {
        Statement::Query(_)
        | Statement::ShowVariable { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowTables { .. }
        | Statement::ShowColumns { .. } => true,
        Statement::Explain {
            analyze: false,
            statement,
            ..
        } => is_read_only_statement(statement),
        _ => false,
    }
}

/// Detect an `UPDATE` or `DELETE` statement that has no `WHERE` clause.
/// Returns a human-readable warning reason if found.
pub fn find_unsafe_mutation_without_where(sql: &str) -> Option<&'static str> {
    let dialect = PostgreSqlDialect {};
    let Ok(stmts) = Parser::parse_sql(&dialect, sql) else {
        return None;
    };
    for stmt in &stmts {
        match stmt {
            Statement::Update(update) if update.selection.is_none() => {
                return Some(
                    "UPDATE statement has no WHERE clause and will modify every row in the table.",
                );
            }
            Statement::Delete(delete) if delete.selection.is_none() => {
                return Some(
                    "DELETE statement has no WHERE clause and will delete every row in the table.",
                );
            }
            _ => {}
        }
    }
    None
}

/// Format PostgreSQL SQL statements cleanly into readable multi-line SQL.
/// Uses `sqlparser` to normalize clauses and breaks major SQL keywords onto new lines;
/// falls back to the original trimmed SQL if parsing fails.
pub fn format_sql(sql: &str) -> String {
    let dialect = PostgreSqlDialect {};
    let Ok(stmts) = Parser::parse_sql(&dialect, sql) else {
        return sql.trim().to_string();
    };
    if stmts.is_empty() {
        return sql.trim().to_string();
    }

    let formatted: Vec<String> = stmts
        .iter()
        .map(|stmt| format_single_statement(&stmt.to_string()))
        .collect();
    formatted.join("\n\n")
}

fn format_single_statement(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for kw in [
        " FROM ",
        " WHERE ",
        " INNER JOIN ",
        " LEFT JOIN ",
        " RIGHT JOIN ",
        " FULL JOIN ",
        " CROSS JOIN ",
        " JOIN ",
        " GROUP BY ",
        " HAVING ",
        " ORDER BY ",
        " LIMIT ",
        " OFFSET ",
        " RETURNING ",
        " SET ",
        " VALUES ",
        " UNION ALL ",
        " UNION ",
    ] {
        s = s.replace(kw, &format!("\n{} ", kw.trim()));
    }
    if !s.ends_with(';') {
        s.push(';');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multiple_statements_respecting_strings_and_comments() {
        let sql = "
            SELECT 'a;b' AS x; -- comment ; still comment
            SELECT $$hello;world$$;
            SELECT 3
        ";
        let stmts = split_statements(sql);
        assert_eq!(stmts.len(), 3);
        assert_eq!(stmts[0].text, "SELECT 'a;b' AS x");
        assert!(stmts[1].text.contains("$$hello;world$$"));
        assert_eq!(stmts[2].text, "SELECT 3");
    }

    #[test]
    fn extracts_selected_text_first() {
        let sql = "SELECT 1; SELECT 2;";
        let chosen = extract_executable_sql(sql, Some("SELECT 2"), 0);
        assert_eq!(chosen.as_deref(), Some("SELECT 2"));
    }

    #[test]
    fn extracts_statement_at_cursor() {
        let sql = "SELECT 1;\nSELECT 2;\nSELECT 3;";
        let pos_second = sql.find("SELECT 2").unwrap() + 3;
        assert_eq!(
            extract_executable_sql(sql, None, pos_second).as_deref(),
            Some("SELECT 2")
        );
    }

    #[test]
    fn read_only_sql_allows_select_and_blocks_writes_and_ddl() {
        assert!(is_read_only_sql("SELECT * FROM users WHERE id = 1;"));
        assert!(is_read_only_sql(
            "WITH cte AS (SELECT 1) SELECT * FROM cte;"
        ));
        assert!(is_read_only_sql("EXPLAIN SELECT * FROM users;"));
        assert!(is_read_only_sql("SHOW search_path;"));

        assert!(!is_read_only_sql("INSERT INTO users (name) VALUES ('a');"));
        assert!(!is_read_only_sql(
            "UPDATE users SET name = 'b' WHERE id = 1;"
        ));
        assert!(!is_read_only_sql("DELETE FROM users WHERE id = 1;"));
        assert!(!is_read_only_sql("DROP TABLE users;"));
        assert!(!is_read_only_sql("TRUNCATE TABLE users;"));
        assert!(!is_read_only_sql("EXPLAIN ANALYZE DELETE FROM users;"));
    }

    #[test]
    fn detects_update_and_delete_without_where() {
        assert!(find_unsafe_mutation_without_where("UPDATE users SET active = false;").is_some());
        assert!(find_unsafe_mutation_without_where("DELETE FROM users;").is_some());
        assert!(
            find_unsafe_mutation_without_where("UPDATE users SET active = false WHERE id = 1;")
                .is_none()
        );
        assert!(find_unsafe_mutation_without_where("DELETE FROM users WHERE id = 1;").is_none());
        assert!(find_unsafe_mutation_without_where("SELECT * FROM users;").is_none());
    }

    #[test]
    fn formats_select_into_readable_multiline_sql() {
        let formatted =
            format_sql("select id, name from users where active = true order by id limit 10");
        assert!(formatted.contains("\nFROM users"));
        assert!(formatted.contains("\nWHERE active = true"));
        assert!(formatted.contains("\nORDER BY id"));
        assert!(formatted.ends_with(';'));
    }
}
