//! SQLite schema introspection via `sqlite_master` and `PRAGMA` statements.

use std::collections::{BTreeMap, HashMap, HashSet};

use queryn_core::{
    ColumnMeta, ConstraintMeta, DbObjectInfo, DriverDialect, ErdGraph, ErdTableNode,
    ForeignKeyEdge, IndexMeta, ObjectKind, QuerynError, Result, SchemaInfo,
};
use rusqlite::Connection;

fn master_table_for_schema(schema: &str) -> String {
    if schema.eq_ignore_ascii_case("temp") {
        "sqlite_temp_master".to_string()
    } else {
        format!(
            "{}.sqlite_master",
            DriverDialect::sqlite().quote_ident(schema)
        )
    }
}

fn quote(ident: &str) -> String {
    DriverDialect::sqlite().quote_ident(ident)
}

pub fn list_schemas(conn: &Connection) -> Result<Vec<SchemaInfo>> {
    let mut stmt = conn
        .prepare("PRAGMA database_list")
        .map_err(|e| QuerynError::Query(format!("PRAGMA database_list failed: {e}")))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| QuerynError::Query(format!("read database_list: {e}")))?;

    let mut out = Vec::new();
    for r in rows {
        let name = r.map_err(|e| QuerynError::Query(format!("read schema name: {e}")))?;
        out.push(SchemaInfo { name });
    }
    if out.is_empty() {
        out.push(SchemaInfo {
            name: "main".into(),
        });
    }
    Ok(out)
}

pub fn list_objects(
    conn: &Connection,
    schema: &str,
    kind: ObjectKind,
) -> Result<Vec<DbObjectInfo>> {
    let obj_type = match kind {
        ObjectKind::Table => "table",
        ObjectKind::View => "view",
        ObjectKind::MaterializedView | ObjectKind::Function => return Ok(Vec::new()),
    };
    let master = master_table_for_schema(schema);
    let sql = format!(
        "SELECT name, sql FROM {master} \
         WHERE type = ?1 AND name NOT LIKE 'sqlite_%' \
         ORDER BY LOWER(name) ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| QuerynError::Query(format!("list_objects prepare: {e}")))?;
    let rows = stmt
        .query_map([obj_type], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(|e| QuerynError::Query(format!("list_objects query: {e}")))?;

    let mut out = Vec::new();
    for r in rows {
        let (name, ddl_opt) = r.map_err(|e| QuerynError::Query(format!("read object row: {e}")))?;
        let signature = ddl_opt.as_deref().and_then(extract_table_flags);
        out.push(DbObjectInfo {
            schema: schema.to_string(),
            name,
            kind,
            estimated_rows: None,
            signature,
        });
    }
    Ok(out)
}

/// Detect `WITHOUT ROWID` / `STRICT` modifiers from a SQLite `CREATE TABLE` DDL string.
fn extract_table_flags(ddl: &str) -> Option<String> {
    let upper = ddl.to_ascii_uppercase();
    let mut flags = Vec::new();
    if upper.contains("WITHOUT ROWID") {
        flags.push("WITHOUT ROWID");
    }
    if upper.contains("STRICT") && upper.rfind("STRICT") > upper.rfind(')') {
        flags.push("STRICT");
    }
    if flags.is_empty() {
        None
    } else {
        Some(format!(" [{}]", flags.join(", ")))
    }
}

pub fn list_columns(conn: &Connection, schema: &str, table: &str) -> Result<Vec<ColumnMeta>> {
    // Load FK map first: from_col -> "target_table.target_col"
    let mut fk_map: HashMap<String, String> = HashMap::new();
    let fk_sql = format!(
        "PRAGMA {}.foreign_key_list({})",
        quote(schema),
        quote(table)
    );
    if let Ok(mut fk_stmt) = conn.prepare(&fk_sql)
        && let Ok(fk_rows) = fk_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(2)?,         // table
                r.get::<_, String>(3)?,         // from
                r.get::<_, Option<String>>(4)?, // to
            ))
        })
    {
        for r in fk_rows.flatten() {
            let target = match r.2 {
                Some(to_col) if !to_col.is_empty() => format!("{}.{to_col}", r.0),
                _ => r.0,
            };
            fk_map.insert(r.1, target);
        }
    }

    let info_sql = format!("PRAGMA {}.table_xinfo({})", quote(schema), quote(table));
    let mut stmt = conn
        .prepare(&info_sql)
        .map_err(|e| QuerynError::Query(format!("table_xinfo prepare: {e}")))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,         // name
                r.get::<_, String>(2)?,         // type
                r.get::<_, i64>(3)?,            // notnull
                r.get::<_, Option<String>>(4)?, // dflt_value
                r.get::<_, i64>(5)?,            // pk (>0 if part of PK)
                r.get::<_, i64>(6)?,            // hidden (0=normal, 1=hidden, 2=virtual, 3=stored)
            ))
        })
        .map_err(|e| QuerynError::Query(format!("table_xinfo query: {e}")))?;

    let mut cols = Vec::new();
    for r in rows {
        let (name, raw_type, notnull, default_value, pk, hidden) =
            r.map_err(|e| QuerynError::Query(format!("read column row: {e}")))?;
        // Skip internal hidden columns (hidden == 1), keep normal (0) and generated (2, 3).
        if hidden == 1 {
            continue;
        }
        let data_type = if raw_type.trim().is_empty() {
            "ANY".to_string()
        } else {
            raw_type
        };
        let fk_target = fk_map.get(&name).cloned();
        cols.push(ColumnMeta {
            name,
            data_type,
            is_nullable: notnull == 0 && pk == 0,
            is_primary_key: pk > 0,
            is_foreign_key: fk_target.is_some(),
            foreign_target: fk_target,
            default_value,
        });
    }
    Ok(cols)
}

pub fn list_indexes(conn: &Connection, schema: &str, table: &str) -> Result<Vec<IndexMeta>> {
    let idx_list_sql = format!("PRAGMA {}.index_list({})", quote(schema), quote(table));
    let mut stmt = conn
        .prepare(&idx_list_sql)
        .map_err(|e| QuerynError::Query(format!("index_list prepare: {e}")))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,   // name
                r.get::<_, i64>(2)? != 0, // unique
                r.get::<_, String>(3)?,   // origin: 'c', 'u', 'pk'
                r.get::<_, i64>(4)? != 0, // partial
            ))
        })
        .map_err(|e| QuerynError::Query(format!("index_list query: {e}")))?;

    let master = master_table_for_schema(schema);
    let mut out = Vec::new();
    for r in rows {
        let (idx_name, is_unique, origin, is_partial) =
            r.map_err(|e| QuerynError::Query(format!("read index row: {e}")))?;
        let mut columns = Vec::new();
        let info_sql = format!("PRAGMA {}.index_info({})", quote(schema), quote(&idx_name));
        if let Ok(mut info_stmt) = conn.prepare(&info_sql)
            && let Ok(info_rows) = info_stmt.query_map([], |ir| ir.get::<_, Option<String>>(2))
        {
            for col in info_rows.flatten().flatten() {
                columns.push(col);
            }
        }
        let definition: String = conn
            .query_row(
                &format!("SELECT sql FROM {master} WHERE type = 'index' AND name = ?1"),
                [&idx_name],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
            .unwrap_or_default();

        let predicate = if is_partial {
            definition
                .to_ascii_uppercase()
                .find(" WHERE ")
                .map(|pos| definition[pos + 7..].trim().to_string())
        } else {
            None
        };

        out.push(IndexMeta {
            name: idx_name,
            columns,
            is_unique,
            is_primary: origin == "pk",
            method: "btree".into(),
            predicate,
            definition,
        });
    }
    Ok(out)
}

pub fn list_constraints(
    conn: &Connection,
    schema: &str,
    table: &str,
) -> Result<Vec<ConstraintMeta>> {
    let mut out = Vec::new();

    // Primary key columns
    let cols = list_columns(conn, schema, table)?;
    let pk_cols: Vec<String> = cols
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.clone())
        .collect();
    if !pk_cols.is_empty() {
        out.push(ConstraintMeta {
            name: format!("{table}_pkey"),
            kind: "PRIMARY KEY".into(),
            definition: format!("PRIMARY KEY ({})", pk_cols.join(", ")),
        });
    }

    // Foreign keys
    let fk_sql = format!(
        "PRAGMA {}.foreign_key_list({})",
        quote(schema),
        quote(table)
    );
    if let Ok(mut fk_stmt) = conn.prepare(&fk_sql)
        && let Ok(fk_rows) = fk_stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })
    {
        for (id, ref_table, from_col, to_col) in fk_rows.flatten() {
            let to_str = to_col.unwrap_or_else(|| from_col.clone());
            out.push(ConstraintMeta {
                name: format!("fk_{table}_{id}"),
                kind: "FOREIGN KEY".into(),
                definition: format!("FOREIGN KEY ({from_col}) REFERENCES {ref_table}({to_str})"),
            });
        }
    }

    Ok(out)
}

pub fn build_erd_graph(
    conn: &Connection,
    schema: &str,
    focus_table: Option<&str>,
) -> Result<ErdGraph> {
    let tables_info = list_objects(conn, schema, ObjectKind::Table)?;
    let mut table_cols: BTreeMap<String, Vec<ColumnMeta>> = BTreeMap::new();
    let mut all_edges: Vec<ForeignKeyEdge> = Vec::new();

    for tbl in &tables_info {
        let cols = list_columns(conn, schema, &tbl.name)?;
        table_cols.insert(tbl.name.clone(), cols);

        let fk_sql = format!(
            "PRAGMA {}.foreign_key_list({})",
            quote(schema),
            quote(&tbl.name)
        );
        if let Ok(mut fk_stmt) = conn.prepare(&fk_sql)
            && let Ok(fk_rows) = fk_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
        {
            for (id, ref_table, from_col, to_col) in fk_rows.flatten() {
                all_edges.push(ForeignKeyEdge {
                    constraint_name: format!("fk_{}_{id}", tbl.name),
                    from_schema: schema.to_string(),
                    from_table: tbl.name.clone(),
                    from_column: from_col.clone(),
                    to_schema: schema.to_string(),
                    to_table: ref_table,
                    to_column: to_col.unwrap_or(from_col),
                });
            }
        }
    }

    let (tables, edges) = if let Some(focus) = focus_table {
        let mut included: HashSet<String> = HashSet::new();
        included.insert(focus.to_string());
        let filtered_edges: Vec<ForeignKeyEdge> = all_edges
            .into_iter()
            .filter(|e| e.from_table == focus || e.to_table == focus)
            .collect();
        for e in &filtered_edges {
            included.insert(e.from_table.clone());
            included.insert(e.to_table.clone());
        }
        let nodes = table_cols
            .into_iter()
            .filter(|(name, _)| included.contains(name))
            .map(|(name, columns)| ErdTableNode {
                schema: schema.to_string(),
                name,
                columns,
            })
            .collect();
        (nodes, filtered_edges)
    } else {
        let nodes = table_cols
            .into_iter()
            .map(|(name, columns)| ErdTableNode {
                schema: schema.to_string(),
                name,
                columns,
            })
            .collect();
        (nodes, all_edges)
    };

    Ok(ErdGraph {
        schema: schema.to_string(),
        focus_table: focus_table.map(str::to_string),
        tables,
        edges,
    })
}

pub fn get_object_ddl(conn: &Connection, kind: &str, schema: &str, name: &str) -> Result<String> {
    let master = master_table_for_schema(schema);
    let sqlite_type = match kind {
        "table" => "table",
        "view" => "view",
        "index" => "index",
        "trigger" => "trigger",
        other => {
            return Err(QuerynError::Query(format!(
                "SQLite does not support DDL lookup for object kind '{other}'"
            )));
        }
    };

    let main_sql: String = conn
        .query_row(
            &format!("SELECT sql FROM {master} WHERE type = ?1 AND name = ?2"),
            [sqlite_type, name],
            |r| r.get::<_, Option<String>>(0),
        )
        .map_err(|e| QuerynError::Query(format!("DDL lookup for '{name}' failed: {e}")))?
        .unwrap_or_default();

    let mut out = String::new();
    if !main_sql.is_empty() {
        out.push_str(main_sql.trim_end_matches(';'));
        out.push_str(";\n");
    }

    if sqlite_type == "table" {
        let mut idx_stmt = conn
            .prepare(&format!(
                "SELECT sql FROM {master} WHERE type = 'index' AND tbl_name = ?1 AND sql IS NOT NULL ORDER BY name"
            ))
            .map_err(|e| QuerynError::Query(format!("index DDL lookup: {e}")))?;
        let idx_ddls: Vec<String> = idx_stmt
            .query_map([name], |r| r.get::<_, String>(0))
            .map_err(|e| QuerynError::Query(format!("read index DDL: {e}")))?
            .flatten()
            .collect();
        if !idx_ddls.is_empty() {
            out.push_str("\n-- Indexes\n");
            for d in idx_ddls {
                out.push_str(d.trim_end_matches(';'));
                out.push_str(";\n");
            }
        }

        let mut trg_stmt = conn
            .prepare(&format!(
                "SELECT sql FROM {master} WHERE type = 'trigger' AND tbl_name = ?1 AND sql IS NOT NULL ORDER BY name"
            ))
            .map_err(|e| QuerynError::Query(format!("trigger DDL lookup: {e}")))?;
        let trg_ddls: Vec<String> = trg_stmt
            .query_map([name], |r| r.get::<_, String>(0))
            .map_err(|e| QuerynError::Query(format!("read trigger DDL: {e}")))?
            .flatten()
            .collect();
        if !trg_ddls.is_empty() {
            out.push_str("\n-- Triggers\n");
            for d in trg_ddls {
                out.push_str(d.trim_end_matches(';'));
                out.push_str(";\n");
            }
        }
    }

    Ok(out)
}
