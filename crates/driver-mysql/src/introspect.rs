//! MySQL / MariaDB introspection via `information_schema` and `SHOW` statements.

use std::collections::{BTreeMap, HashMap, HashSet};

use mysql_async::prelude::Queryable as _;
use mysql_async::{Conn, Row};
use queryn_core::{
    ColumnMeta, ConstraintMeta, DbObjectInfo, DriverDialect, ErdGraph, ErdTableNode,
    ForeignKeyEdge, IndexMeta, ObjectKind, QuerynError, Result, SchemaInfo,
};

pub async fn list_databases(conn: &mut Conn) -> Result<Vec<String>> {
    let dbs: Vec<String> = conn
        .query("SHOW DATABASES")
        .await
        .map_err(|e| QuerynError::Query(format!("SHOW DATABASES failed: {e}")))?;

    let mut user_dbs = Vec::new();
    let mut sys_dbs = Vec::new();
    for db in dbs {
        if matches!(
            db.as_str(),
            "information_schema" | "mysql" | "performance_schema" | "sys"
        ) {
            sys_dbs.push(db);
        } else {
            user_dbs.push(db);
        }
    }
    user_dbs.sort_by_key(|s| s.to_ascii_lowercase());
    sys_dbs.sort_by_key(|s| s.to_ascii_lowercase());
    user_dbs.extend(sys_dbs);
    Ok(user_dbs)
}

pub fn list_schemas_for_db(db_name: &str) -> Vec<SchemaInfo> {
    if db_name.trim().is_empty() {
        Vec::new()
    } else {
        vec![SchemaInfo {
            name: db_name.to_string(),
        }]
    }
}

pub async fn list_objects(
    conn: &mut Conn,
    database: &str,
    kind: ObjectKind,
) -> Result<Vec<DbObjectInfo>> {
    match kind {
        ObjectKind::Table => {
            let rows: Vec<(String, Option<i64>, Option<String>)> = conn
                .exec(
                    "SELECT TABLE_NAME, TABLE_ROWS, ENGINE \
                     FROM information_schema.TABLES \
                     WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' \
                     ORDER BY TABLE_NAME",
                    (database,),
                )
                .await
                .map_err(|e| QuerynError::Query(format!("list tables failed: {e}")))?;

            Ok(rows
                .into_iter()
                .map(|(name, est, engine)| DbObjectInfo {
                    schema: database.to_string(),
                    name,
                    kind: ObjectKind::Table,
                    estimated_rows: est,
                    signature: engine
                        .filter(|e| !e.eq_ignore_ascii_case("InnoDB") && !e.is_empty())
                        .map(|e| format!(" [{e}]")),
                })
                .collect())
        }
        ObjectKind::View => {
            let rows: Vec<String> = conn
                .exec(
                    "SELECT TABLE_NAME \
                     FROM information_schema.TABLES \
                     WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'VIEW' \
                     ORDER BY TABLE_NAME",
                    (database,),
                )
                .await
                .map_err(|e| QuerynError::Query(format!("list views failed: {e}")))?;

            Ok(rows
                .into_iter()
                .map(|name| DbObjectInfo {
                    schema: database.to_string(),
                    name,
                    kind: ObjectKind::View,
                    estimated_rows: None,
                    signature: None,
                })
                .collect())
        }
        ObjectKind::Function => {
            let rows: Vec<(String, String)> = conn
                .exec(
                    "SELECT ROUTINE_NAME, ROUTINE_TYPE \
                     FROM information_schema.ROUTINES \
                     WHERE ROUTINE_SCHEMA = ? \
                     ORDER BY ROUTINE_NAME",
                    (database,),
                )
                .await
                .map_err(|e| QuerynError::Query(format!("list routines failed: {e}")))?;

            Ok(rows
                .into_iter()
                .map(|(name, rtype)| DbObjectInfo {
                    schema: database.to_string(),
                    name,
                    kind: ObjectKind::Function,
                    estimated_rows: None,
                    signature: Some(format!(" [{}]", rtype.to_ascii_lowercase())),
                })
                .collect())
        }
        ObjectKind::MaterializedView => Ok(Vec::new()),
    }
}

pub async fn list_columns(conn: &mut Conn, database: &str, table: &str) -> Result<Vec<ColumnMeta>> {
    let fk_rows: Vec<(String, String, String)> = conn
        .exec(
            "SELECT COLUMN_NAME, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
             FROM information_schema.KEY_COLUMN_USAGE \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND REFERENCED_TABLE_NAME IS NOT NULL",
            (database, table),
        )
        .await
        .unwrap_or_default();

    let mut fk_map: HashMap<String, String> = HashMap::new();
    for (col, ref_tbl, ref_col) in fk_rows {
        fk_map.insert(col, format!("{ref_tbl}.{ref_col}"));
    }

    let rows: Vec<(String, String, String, String, Option<String>, String)> = conn
        .exec(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY, COLUMN_DEFAULT, EXTRA \
             FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
             ORDER BY ORDINAL_POSITION",
            (database, table),
        )
        .await
        .map_err(|e| QuerynError::Query(format!("list columns failed: {e}")))?;

    Ok(rows
        .into_iter()
        .map(|(name, col_type, nullable, key, default_val, extra)| {
            let fk_target = fk_map.get(&name).cloned();
            let display_type = if extra.trim().is_empty() {
                col_type
            } else {
                format!("{col_type} ({extra})")
            };
            ColumnMeta {
                name,
                data_type: display_type,
                is_nullable: nullable.eq_ignore_ascii_case("YES"),
                is_primary_key: key.eq_ignore_ascii_case("PRI"),
                is_foreign_key: fk_target.is_some(),
                foreign_target: fk_target,
                default_value: default_val,
            }
        })
        .collect())
}

pub async fn list_indexes(conn: &mut Conn, database: &str, table: &str) -> Result<Vec<IndexMeta>> {
    let rows: Vec<(String, i64, String, String)> = conn
        .exec(
            "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME, INDEX_TYPE \
             FROM information_schema.STATISTICS \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
             ORDER BY INDEX_NAME, SEQ_IN_INDEX",
            (database, table),
        )
        .await
        .map_err(|e| QuerynError::Query(format!("list indexes failed: {e}")))?;

    let mut grouped: BTreeMap<String, IndexMeta> = BTreeMap::new();
    for (idx_name, non_unique, col_name, idx_type) in rows {
        let entry = grouped
            .entry(idx_name.clone())
            .or_insert_with(|| IndexMeta {
                name: idx_name.clone(),
                columns: Vec::new(),
                is_unique: non_unique == 0,
                is_primary: idx_name.eq_ignore_ascii_case("PRIMARY"),
                method: idx_type.to_ascii_lowercase(),
                predicate: None,
                definition: String::new(),
            });
        entry.columns.push(col_name);
    }

    Ok(grouped.into_values().collect())
}

pub async fn list_constraints(
    conn: &mut Conn,
    database: &str,
    table: &str,
) -> Result<Vec<ConstraintMeta>> {
    let rows: Vec<(String, String)> = conn
        .exec(
            "SELECT CONSTRAINT_NAME, CONSTRAINT_TYPE \
             FROM information_schema.TABLE_CONSTRAINTS \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
             ORDER BY CONSTRAINT_TYPE, CONSTRAINT_NAME",
            (database, table),
        )
        .await
        .map_err(|e| QuerynError::Query(format!("list constraints failed: {e}")))?;

    Ok(rows
        .into_iter()
        .map(|(name, kind)| ConstraintMeta {
            definition: format!("{kind} ({name})"),
            name,
            kind,
        })
        .collect())
}

pub async fn build_erd_graph(
    conn: &mut Conn,
    database: &str,
    focus_table: Option<&str>,
) -> Result<ErdGraph> {
    let col_rows: Vec<(String, String, String, String, String)> = conn
        .exec(
            "SELECT c.TABLE_NAME, c.COLUMN_NAME, c.COLUMN_TYPE, c.IS_NULLABLE, c.COLUMN_KEY \
             FROM information_schema.COLUMNS c \
             JOIN information_schema.TABLES t \
               ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
             WHERE c.TABLE_SCHEMA = ? AND t.TABLE_TYPE = 'BASE TABLE' \
             ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION",
            (database,),
        )
        .await
        .map_err(|e| QuerynError::Query(format!("ERD columns query failed: {e}")))?;

    let mut table_cols: BTreeMap<String, Vec<ColumnMeta>> = BTreeMap::new();
    for (tbl, col, col_type, nullable, key) in col_rows {
        table_cols.entry(tbl).or_default().push(ColumnMeta {
            name: col,
            data_type: col_type,
            is_nullable: nullable.eq_ignore_ascii_case("YES"),
            is_primary_key: key.eq_ignore_ascii_case("PRI"),
            is_foreign_key: false,
            foreign_target: None,
            default_value: None,
        });
    }

    let fk_rows: Vec<(String, String, String, String, String, String)> = conn
        .exec(
            "SELECT CONSTRAINT_NAME, TABLE_NAME, COLUMN_NAME, \
                    REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
             FROM information_schema.KEY_COLUMN_USAGE \
             WHERE TABLE_SCHEMA = ? AND REFERENCED_TABLE_NAME IS NOT NULL",
            (database,),
        )
        .await
        .map_err(|e| QuerynError::Query(format!("ERD foreign keys query failed: {e}")))?;

    let all_edges: Vec<ForeignKeyEdge> = fk_rows
        .into_iter()
        .map(|(cname, from_t, from_c, to_s, to_t, to_c)| ForeignKeyEdge {
            constraint_name: cname,
            from_schema: database.to_string(),
            from_table: from_t,
            from_column: from_c,
            to_schema: to_s,
            to_table: to_t,
            to_column: to_c,
        })
        .collect();

    let (tables, edges) = if let Some(focus) = focus_table {
        let mut included: HashSet<String> = HashSet::new();
        included.insert(focus.to_string());
        let filtered: Vec<ForeignKeyEdge> = all_edges
            .into_iter()
            .filter(|e| e.from_table == focus || e.to_table == focus)
            .collect();
        for e in &filtered {
            included.insert(e.from_table.clone());
            included.insert(e.to_table.clone());
        }
        let nodes = table_cols
            .into_iter()
            .filter(|(n, _)| included.contains(n))
            .map(|(name, columns)| ErdTableNode {
                schema: database.to_string(),
                name,
                columns,
            })
            .collect();
        (nodes, filtered)
    } else {
        let nodes = table_cols
            .into_iter()
            .map(|(name, columns)| ErdTableNode {
                schema: database.to_string(),
                name,
                columns,
            })
            .collect();
        (nodes, all_edges)
    };

    Ok(ErdGraph {
        schema: database.to_string(),
        focus_table: focus_table.map(str::to_string),
        tables,
        edges,
    })
}

pub async fn get_object_ddl(
    conn: &mut Conn,
    kind: &str,
    database: &str,
    name: &str,
) -> Result<String> {
    let d = DriverDialect::mysql();
    let qual = d.quote_qualified(database, name);
    let (sql, col_ix) = match kind {
        "table" => (format!("SHOW CREATE TABLE {qual}"), 1usize),
        "view" => (format!("SHOW CREATE VIEW {qual}"), 1usize),
        "function" => (format!("SHOW CREATE FUNCTION {qual}"), 2usize),
        "procedure" => (format!("SHOW CREATE PROCEDURE {qual}"), 2usize),
        "trigger" => (format!("SHOW CREATE TRIGGER {qual}"), 2usize),
        other => {
            return Err(QuerynError::Query(format!(
                "MySQL does not support SHOW CREATE for '{other}'"
            )));
        }
    };

    let row: Option<Row> = conn
        .query_first(&sql)
        .await
        .map_err(|e| QuerynError::Query(format!("{sql} failed: {e}")))?;
    let Some(row) = row else {
        return Err(QuerynError::Query(format!("Object '{name}' not found")));
    };
    let ddl: String = row.get(col_ix).unwrap_or_default();
    Ok(format!("{};", ddl.trim_end_matches(';')))
}
