//! SQLite backup (`VACUUM INTO` for `.db`/`.sqlite`, or SQL dump for `.sql`) and SQL restore.

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::Path;

use queryn_core::{CellValue, DriverDialect, FallbackDumpReport, QuerynError, Result};
use rusqlite::Connection;

use crate::types::value_ref_to_cell;

fn cell_to_sqlite_literal(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => "NULL".to_string(),
        CellValue::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        CellValue::Int(i) => i.to_string(),
        CellValue::Float(f) => {
            if f.is_nan() || f.is_infinite() {
                "NULL".to_string()
            } else {
                f.to_string()
            }
        }
        CellValue::Bytes(bytes) => {
            let mut out = String::with_capacity(bytes.len() * 2 + 3);
            out.push_str("X'");
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "{b:02X}");
            }
            out.push('\'');
            out
        }
        CellValue::Numeric(s) | CellValue::Text(s) | CellValue::Json(s) | CellValue::Array(s) => {
            DriverDialect::sqlite().quote_literal(s)
        }
    }
}

/// Back up a SQLite database to `dest_path`.
///
/// - `.db` / `.sqlite` / `.sqlite3` → uses SQLite's native `VACUUM INTO ?1` (atomic snapshot).
/// - `.sql` (or any other extension) → exports a SQL script with schema DDL, table data, indexes,
///   views, and triggers.
pub fn backup_sqlite(conn: &Connection, dest_path: &Path) -> Result<Option<FallbackDumpReport>> {
    let ext = dest_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if matches!(ext.as_str(), "db" | "sqlite" | "sqlite3" | "backup") {
        if dest_path.exists() {
            std::fs::remove_file(dest_path).map_err(|e| {
                QuerynError::Storage(format!("failed to overwrite existing backup file: {e}"))
            })?;
        }
        let path_str = dest_path.to_string_lossy().to_string();
        conn.execute("VACUUM INTO ?1", [&path_str])
            .map_err(|e| QuerynError::Query(format!("VACUUM INTO failed: {e}")))?;
        return Ok(None);
    }

    let file = File::create(dest_path)
        .map_err(|e| QuerynError::Storage(format!("failed to create SQL dump file: {e}")))?;
    let mut w = BufWriter::new(file);
    let d = DriverDialect::sqlite();

    writeln!(w, "-- Queryn SQLite SQL Dump")
        .map_err(|e| QuerynError::Storage(format!("write dump header: {e}")))?;
    writeln!(w, "PRAGMA foreign_keys = OFF;\nBEGIN TRANSACTION;\n")
        .map_err(|e| QuerynError::Storage(format!("write dump header: {e}")))?;

    let mut tables = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT name, sql FROM main.sqlite_master \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND sql IS NOT NULL \
                 ORDER BY name",
            )
            .map_err(|e| QuerynError::Query(format!("list tables for dump: {e}")))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| QuerynError::Query(format!("query tables for dump: {e}")))?;
        for r in rows {
            tables.push(r.map_err(|e| QuerynError::Query(format!("read table ddl: {e}")))?);
        }
    }

    let mut total_rows = 0u64;
    for (name, ddl) in &tables {
        writeln!(w, "{};", ddl.trim_end_matches(';'))
            .map_err(|e| QuerynError::Storage(format!("write table ddl: {e}")))?;

        let select_sql = format!("SELECT * FROM {}", d.quote_ident(name));
        let mut stmt = conn
            .prepare(&select_sql)
            .map_err(|e| QuerynError::Query(format!("dump select '{name}': {e}")))?;
        let col_count = stmt.column_count();
        let mut rows = stmt
            .query([])
            .map_err(|e| QuerynError::Query(format!("dump query '{name}': {e}")))?;
        while let Some(row) = rows
            .next()
            .map_err(|e| QuerynError::Query(format!("dump row '{name}': {e}")))?
        {
            let mut vals = Vec::with_capacity(col_count);
            for i in 0..col_count {
                let v = row
                    .get_ref(i)
                    .map_err(|e| QuerynError::Query(format!("read dump cell: {e}")))?;
                vals.push(cell_to_sqlite_literal(&value_ref_to_cell(v)));
            }
            writeln!(
                w,
                "INSERT INTO {} VALUES ({});",
                d.quote_ident(name),
                vals.join(", ")
            )
            .map_err(|e| QuerynError::Storage(format!("write insert: {e}")))?;
            total_rows += 1;
        }
        writeln!(w).map_err(|e| QuerynError::Storage(format!("write newline: {e}")))?;
    }

    let mut indexes = 0usize;
    {
        let mut stmt = conn
            .prepare(
                "SELECT type, sql FROM main.sqlite_master \
                 WHERE type IN ('index', 'view', 'trigger') AND sql IS NOT NULL \
                 ORDER BY type, name",
            )
            .map_err(|e| QuerynError::Query(format!("list secondary objects: {e}")))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| QuerynError::Query(format!("query secondary objects: {e}")))?;
        for r in rows {
            let (ty, sql) =
                r.map_err(|e| QuerynError::Query(format!("read secondary object: {e}")))?;
            if ty == "index" {
                indexes += 1;
            }
            writeln!(w, "{};", sql.trim_end_matches(';'))
                .map_err(|e| QuerynError::Storage(format!("write secondary ddl: {e}")))?;
        }
    }

    writeln!(w, "\nCOMMIT;\nPRAGMA foreign_keys = ON;")
        .map_err(|e| QuerynError::Storage(format!("write footer: {e}")))?;
    w.flush()
        .map_err(|e| QuerynError::Storage(format!("flush dump: {e}")))?;

    Ok(Some(FallbackDumpReport {
        tables: tables.len(),
        rows: total_rows,
        sequences: 0,
        indexes,
    }))
}

pub fn restore_sqlite_sql(conn: &Connection, src_path: &Path) -> Result<()> {
    let sql = std::fs::read_to_string(src_path)
        .map_err(|e| QuerynError::Storage(format!("failed to read SQL restore file: {e}")))?;
    conn.execute_batch(&sql)
        .map_err(|e| QuerynError::Query(format!("SQLite restore failed: {e}")))
}
