//! Pure-Rust PostgreSQL SQL dump fallback used when `pg_dump` is not available.
//!
//! Exports non-system schemas, sequences, base tables (columns, PK/UNIQUE/CHECK constraints),
//! batched `INSERT` data in FK dependency order, foreign key constraints, secondary indexes,
//! and sequence `setval(...)` state. Functions, triggers, views, and other objects are
//! intentionally not included; install `pg_dump` for complete backups.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::Path;

use futures_util::{TryStreamExt as _, pin_mut};
pub use queryn_core::FallbackDumpReport;
use queryn_core::{CellValue, ObjectKind, QuerynError, Result};

use crate::types::row_to_cells;
use crate::{PgConnection, format_pg_error};

const INSERT_BATCH_SIZE: usize = 100;

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn cell_to_dump_literal(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => "NULL".to_string(),
        CellValue::Bool(b) => b.to_string(),
        CellValue::Int(i) => i.to_string(),
        CellValue::Float(f) => {
            if f.is_nan() {
                "'NaN'::double precision".into()
            } else if f.is_infinite() {
                if f.is_sign_positive() {
                    "'Infinity'::double precision".into()
                } else {
                    "'-Infinity'::double precision".into()
                }
            } else {
                f.to_string()
            }
        }
        CellValue::Numeric(s) => {
            if matches!(s.as_str(), "NaN" | "Infinity" | "-Infinity") {
                format!("'{s}'::numeric")
            } else {
                s.clone()
            }
        }
        CellValue::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2 + 5);
            hex.push_str("'\\x");
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            hex.push('\'');
            hex
        }
        CellValue::Json(s) | CellValue::Array(s) | CellValue::Text(s) => {
            format!("'{}'", s.replace('\'', "''"))
        }
    }
}

/// Qualified `(schema, table)` identifier pair.
pub type TableKey = (String, String);

/// Topologically sort `(schema, table)` nodes so referenced parent tables come before
/// referencing child tables. Cycles are broken deterministically in lexicographic order.
pub fn topo_sort_tables(
    tables: &[TableKey],
    fk_edges: &[(TableKey, TableKey)], // (child, parent)
) -> Vec<TableKey> {
    let table_set: BTreeSet<TableKey> = tables.iter().cloned().collect();
    let mut in_degree: BTreeMap<TableKey, usize> =
        table_set.iter().map(|t| (t.clone(), 0usize)).collect();
    let mut children_of: HashMap<TableKey, Vec<TableKey>> = HashMap::new();

    for (child, parent) in fk_edges {
        if child == parent || !table_set.contains(child) || !table_set.contains(parent) {
            continue;
        }
        children_of
            .entry(parent.clone())
            .or_default()
            .push(child.clone());
        if let Some(deg) = in_degree.get_mut(child) {
            *deg += 1;
        }
    }

    let mut queue: VecDeque<TableKey> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(t, _)| t.clone())
        .collect();

    let mut ordered = Vec::with_capacity(table_set.len());
    let mut visited = BTreeSet::new();

    while let Some(node) = queue.pop_front() {
        if !visited.insert(node.clone()) {
            continue;
        }
        ordered.push(node.clone());
        if let Some(kids) = children_of.get(&node) {
            for kid in kids {
                if let Some(deg) = in_degree.get_mut(kid) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        queue.push_back(kid.clone());
                    }
                }
            }
        }
    }

    // Append any remaining nodes involved in circular FKs deterministically.
    for t in table_set {
        if !visited.contains(&t) {
            ordered.push(t);
        }
    }
    ordered
}

impl PgConnection {
    /// Pure-Rust SQL dump fallback exporting schemas, sequences, tables, batched INSERT data,
    /// foreign keys, indexes, and sequence `setval`s in dependency order.
    pub async fn dump_database_sql_fallback(
        &self,
        database: &str,
        dest_path: &Path,
    ) -> Result<FallbackDumpReport> {
        let db_conn = self.connect_database(database).await?;
        let schemas = db_conn.list_schemas().await?;
        let user_schemas: Vec<String> = schemas
            .into_iter()
            .map(|s| s.name)
            .filter(|n| !matches!(n.as_str(), "pg_catalog" | "information_schema"))
            .collect();

        let file = File::create(dest_path)
            .map_err(|e| QuerynError::Storage(format!("failed to create dump file: {e}")))?;
        let mut w = BufWriter::new(file);

        writeln!(
            w,
            "-- Queryn Pure-Rust SQL Dump (fallback — pg_dump not found)\n\
             -- Database: {database}\n\
             -- Note: Exports schemas, sequences, tables, data, constraints, and indexes only.\n\
             -- Functions, triggers, views, and other objects are NOT included.\n\
             SET standard_conforming_strings = on;\n"
        )
        .map_err(|e| QuerynError::Storage(format!("write dump header: {e}")))?;

        // 1. Schemas (skip `public` creation since it exists by default, or use IF NOT EXISTS).
        for schema in &user_schemas {
            if schema != "public" {
                writeln!(w, "CREATE SCHEMA IF NOT EXISTS {};", quote_ident(schema))
                    .map_err(|e| QuerynError::Storage(format!("write schema ddl: {e}")))?;
            }
        }

        // 2. Sequences
        let seq_rows = db_conn
            .client()
            .query(
                "SELECT n.nspname, c.relname, s.seqstart, s.seqincrement, s.seqmin, s.seqmax, s.seqcycle \
                 FROM pg_catalog.pg_sequence s \
                 JOIN pg_catalog.pg_class c ON c.oid = s.seqrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') \
                   AND n.nspname NOT LIKE 'pg_%' \
                 ORDER BY n.nspname, c.relname",
                &[],
            )
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        let mut sequences: Vec<(String, String)> = Vec::new();
        if !seq_rows.is_empty() {
            writeln!(w, "\n-- Sequences")
                .map_err(|e| QuerynError::Storage(format!("write sequences header: {e}")))?;
            for r in seq_rows {
                let s_schema: String = r.get(0);
                let s_name: String = r.get(1);
                let start: i64 = r.get(2);
                let inc: i64 = r.get(3);
                let min_v: i64 = r.get(4);
                let max_v: i64 = r.get(5);
                let cycle: bool = r.get(6);
                let cycle_kw = if cycle { "CYCLE" } else { "NO CYCLE" };
                writeln!(
                    w,
                    "CREATE SEQUENCE IF NOT EXISTS {}.{} START WITH {start} INCREMENT BY {inc} MINVALUE {min_v} MAXVALUE {max_v} {cycle_kw};",
                    quote_ident(&s_schema),
                    quote_ident(&s_name)
                )
                .map_err(|e| QuerynError::Storage(format!("write sequence ddl: {e}")))?;
                sequences.push((s_schema, s_name));
            }
        }

        // 3. Collect all user base tables and FK edges for dependency ordering.
        let mut all_tables: Vec<(String, String)> = Vec::new();
        for schema in &user_schemas {
            let objs = db_conn.list_objects(schema, ObjectKind::Table).await?;
            for obj in objs {
                all_tables.push((schema.clone(), obj.name));
            }
        }

        let fk_rows = db_conn
            .client()
            .query(
                "SELECT fn.nspname, fc.relname, tn.nspname, tc.relname \
                 FROM pg_catalog.pg_constraint con \
                 JOIN pg_catalog.pg_class fc ON fc.oid = con.conrelid \
                 JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace \
                 JOIN pg_catalog.pg_class tc ON tc.oid = con.confrelid \
                 JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace \
                 WHERE con.contype = 'f'",
                &[],
            )
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        let fk_edges: Vec<((String, String), (String, String))> = fk_rows
            .into_iter()
            .map(|r| ((r.get(0), r.get(1)), (r.get(2), r.get(3))))
            .collect();
        let ordered_tables = topo_sort_tables(&all_tables, &fk_edges);

        // 4. Emit CREATE TABLE (columns + PK/UNIQUE/CHECK), deferring FKs & secondary indexes.
        let mut deferred_fks: Vec<String> = Vec::new();
        let mut deferred_indexes: Vec<String> = Vec::new();

        for (schema, table) in &ordered_tables {
            let cols = db_conn.list_columns(schema, table).await?;
            let cons = db_conn.list_constraints(schema, table).await?;
            let idxs = db_conn.list_indexes(schema, table).await?;

            let qualified = format!("{}.{}", quote_ident(schema), quote_ident(table));
            let mut items = Vec::new();
            for col in &cols {
                let mut line = format!("    {} {}", quote_ident(&col.name), col.data_type);
                if !col.is_nullable {
                    line.push_str(" NOT NULL");
                }
                if let Some(def) = &col.default_value {
                    line.push_str(&format!(" DEFAULT {def}"));
                }
                items.push(line);
            }
            for con in &cons {
                if con.kind == "FOREIGN KEY" {
                    deferred_fks.push(format!(
                        "ALTER TABLE {qualified} ADD CONSTRAINT {} {};",
                        quote_ident(&con.name),
                        con.definition
                    ));
                } else {
                    items.push(format!(
                        "    CONSTRAINT {} {}",
                        quote_ident(&con.name),
                        con.definition
                    ));
                }
            }
            for idx in idxs {
                if !idx.is_primary && !idx.definition.is_empty() {
                    deferred_indexes.push(format!("{};", idx.definition));
                }
            }

            writeln!(w, "\nCREATE TABLE {qualified} (\n{}\n);", items.join(",\n"))
                .map_err(|e| QuerynError::Storage(format!("write table ddl: {e}")))?;
        }

        // 5. Stream data as batched INSERTs in dependency order.
        let mut total_rows = 0u64;
        for (schema, table) in &ordered_tables {
            let qualified = format!("{}.{}", quote_ident(schema), quote_ident(table));
            let stmt = db_conn
                .client()
                .prepare(&format!("SELECT * FROM {qualified}"))
                .await
                .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

            let col_names: Vec<String> = stmt
                .columns()
                .iter()
                .map(|c| quote_ident(c.name()))
                .collect();
            if col_names.is_empty() {
                continue;
            }
            let col_list = col_names.join(", ");

            let empty_params: [&(dyn tokio_postgres::types::ToSql + Sync); 0] = [];
            let stream = db_conn
                .client()
                .query_raw(&stmt, empty_params)
                .await
                .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
            pin_mut!(stream);

            let mut batch: Vec<String> = Vec::with_capacity(INSERT_BATCH_SIZE);
            while let Some(row) = stream
                .try_next()
                .await
                .map_err(|e| QuerynError::Query(format_pg_error(&e)))?
            {
                let cells = row_to_cells(&row);
                let vals: Vec<String> = cells.iter().map(cell_to_dump_literal).collect();
                batch.push(format!("({})", vals.join(", ")));
                total_rows += 1;

                if batch.len() >= INSERT_BATCH_SIZE {
                    writeln!(
                        w,
                        "INSERT INTO {qualified} ({col_list}) VALUES\n    {};",
                        batch.join(",\n    ")
                    )
                    .map_err(|e| QuerynError::Storage(format!("write insert batch: {e}")))?;
                    batch.clear();
                }
            }
            if !batch.is_empty() {
                writeln!(
                    w,
                    "INSERT INTO {qualified} ({col_list}) VALUES\n    {};",
                    batch.join(",\n    ")
                )
                .map_err(|e| QuerynError::Storage(format!("write final insert batch: {e}")))?;
            }
        }

        // 6. Deferred Foreign Key constraints & secondary indexes
        if !deferred_fks.is_empty() {
            writeln!(w, "\n-- Foreign Key Constraints")
                .map_err(|e| QuerynError::Storage(format!("write fk header: {e}")))?;
            for fk in &deferred_fks {
                writeln!(w, "{fk}")
                    .map_err(|e| QuerynError::Storage(format!("write fk ddl: {e}")))?;
            }
        }
        let index_count = deferred_indexes.len();
        if !deferred_indexes.is_empty() {
            writeln!(w, "\n-- Indexes")
                .map_err(|e| QuerynError::Storage(format!("write idx header: {e}")))?;
            for idx in &deferred_indexes {
                writeln!(w, "{idx}")
                    .map_err(|e| QuerynError::Storage(format!("write idx ddl: {e}")))?;
            }
        }

        // 7. Sequence current values (`setval`)
        if !sequences.is_empty() {
            writeln!(w, "\n-- Sequence Values")
                .map_err(|e| QuerynError::Storage(format!("write seqval header: {e}")))?;
            for (s_schema, s_name) in &sequences {
                let q_seq = format!("{}.{}", quote_ident(s_schema), quote_ident(s_name));
                if let Ok(row) = db_conn
                    .client()
                    .query_one(&format!("SELECT last_value, is_called FROM {q_seq}"), &[])
                    .await
                {
                    let last_val: i64 = row.get(0);
                    let is_called: bool = row.get(1);
                    let esc_seq = q_seq.replace('\'', "''");
                    writeln!(
                        w,
                        "SELECT pg_catalog.setval('{esc_seq}', {last_val}, {is_called});"
                    )
                    .map_err(|e| QuerynError::Storage(format!("write setval: {e}")))?;
                }
            }
        }

        w.flush()
            .map_err(|e| QuerynError::Storage(format!("flush dump file: {e}")))?;

        Ok(FallbackDumpReport {
            tables: ordered_tables.len(),
            rows: total_rows,
            sequences: sequences.len(),
            indexes: index_count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topo_sort_places_parents_before_children() {
        let tables = vec![
            ("public".into(), "order_items".into()),
            ("public".into(), "orders".into()),
            ("public".into(), "users".into()),
        ];
        let edges = vec![
            (
                ("public".into(), "orders".into()),
                ("public".into(), "users".into()),
            ),
            (
                ("public".into(), "order_items".into()),
                ("public".into(), "orders".into()),
            ),
        ];
        let sorted = topo_sort_tables(&tables, &edges);
        assert_eq!(
            sorted,
            vec![
                ("public".into(), "users".into()),
                ("public".into(), "orders".into()),
                ("public".into(), "order_items".into()),
            ]
        );
    }

    #[test]
    fn cell_to_dump_literal_handles_bytes_null_and_quotes() {
        assert_eq!(cell_to_dump_literal(&CellValue::Null), "NULL");
        assert_eq!(
            cell_to_dump_literal(&CellValue::Text("a'b".into())),
            "'a''b'"
        );
        assert_eq!(
            cell_to_dump_literal(&CellValue::Bytes(vec![0xDE, 0xAD])),
            "'\\xdead'"
        );
        assert_eq!(
            cell_to_dump_literal(&CellValue::Numeric("NaN".into())),
            "'NaN'::numeric"
        );
    }
}
