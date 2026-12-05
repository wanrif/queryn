//! Parameterized transactional staged mutations for SQLite.

use queryn_core::{DriverDialect, QuerynError, Result, StagedMutation, TypedParam};
use rusqlite::Connection;
use rusqlite::types::Value;

use crate::types::typed_param_to_sqlite_value;

fn build_parameterized_sql(mutation: &StagedMutation) -> (String, Vec<Value>) {
    let d = DriverDialect::sqlite();
    let mut params: Vec<Value> = Vec::new();
    let mut push_param = |p: &TypedParam| -> String {
        if p.value.is_none() {
            "NULL".to_string()
        } else {
            params.push(typed_param_to_sqlite_value(p.value.as_deref(), &p.pg_type));
            "?".to_string()
        }
    };

    match mutation {
        StagedMutation::Update {
            schema,
            table,
            assignments,
            predicates,
        } => {
            let sets: Vec<String> = assignments
                .iter()
                .map(|(col, val)| format!("{} = {}", d.quote_ident(col), push_param(val)))
                .collect();
            let wheres: Vec<String> = predicates
                .iter()
                .map(|(col, val)| {
                    if val.value.is_none() {
                        format!("{} IS NULL", d.quote_ident(col))
                    } else {
                        format!("{} = {}", d.quote_ident(col), push_param(val))
                    }
                })
                .collect();
            let sql = format!(
                "UPDATE {} SET {} WHERE {}",
                d.quote_qualified(schema, table),
                sets.join(", "),
                wheres.join(" AND ")
            );
            (sql, params)
        }
        StagedMutation::Insert {
            schema,
            table,
            columns,
        } => {
            let qual = d.quote_qualified(schema, table);
            if columns.is_empty() {
                return (format!("INSERT INTO {qual} DEFAULT VALUES"), params);
            }
            let cols: Vec<String> = columns.iter().map(|(c, _)| d.quote_ident(c)).collect();
            let vals: Vec<String> = columns.iter().map(|(_, v)| push_param(v)).collect();
            let sql = format!(
                "INSERT INTO {qual} ({}) VALUES ({})",
                cols.join(", "),
                vals.join(", ")
            );
            (sql, params)
        }
        StagedMutation::Delete {
            schema,
            table,
            predicates,
        } => {
            let wheres: Vec<String> = predicates
                .iter()
                .map(|(col, val)| {
                    if val.value.is_none() {
                        format!("{} IS NULL", d.quote_ident(col))
                    } else {
                        format!("{} = {}", d.quote_ident(col), push_param(val))
                    }
                })
                .collect();
            let sql = format!(
                "DELETE FROM {} WHERE {}",
                d.quote_qualified(schema, table),
                wheres.join(" AND ")
            );
            (sql, params)
        }
    }
}

pub fn preview_transaction_sql(mutations: &[StagedMutation]) -> String {
    let d = DriverDialect::sqlite();
    let render_val = |p: &TypedParam| -> String {
        match &p.value {
            None => "NULL".to_string(),
            Some(v) => d.quote_literal(v),
        }
    };

    let mut out = String::from("BEGIN TRANSACTION;\n");
    for m in mutations {
        match m {
            StagedMutation::Update {
                schema,
                table,
                assignments,
                predicates,
            } => {
                let sets: Vec<String> = assignments
                    .iter()
                    .map(|(c, v)| format!("{} = {}", d.quote_ident(c), render_val(v)))
                    .collect();
                let wheres: Vec<String> = predicates
                    .iter()
                    .map(|(c, v)| {
                        if v.value.is_none() {
                            format!("{} IS NULL", d.quote_ident(c))
                        } else {
                            format!("{} = {}", d.quote_ident(c), render_val(v))
                        }
                    })
                    .collect();
                out.push_str(&format!(
                    "UPDATE {} SET {} WHERE {};\n",
                    d.quote_qualified(schema, table),
                    sets.join(", "),
                    wheres.join(" AND ")
                ));
            }
            StagedMutation::Insert {
                schema,
                table,
                columns,
            } => {
                let qual = d.quote_qualified(schema, table);
                if columns.is_empty() {
                    out.push_str(&format!("INSERT INTO {qual} DEFAULT VALUES;\n"));
                } else {
                    let cols: Vec<String> = columns.iter().map(|(c, _)| d.quote_ident(c)).collect();
                    let vals: Vec<String> = columns.iter().map(|(_, v)| render_val(v)).collect();
                    out.push_str(&format!(
                        "INSERT INTO {qual} ({}) VALUES ({});\n",
                        cols.join(", "),
                        vals.join(", ")
                    ));
                }
            }
            StagedMutation::Delete {
                schema,
                table,
                predicates,
            } => {
                let wheres: Vec<String> = predicates
                    .iter()
                    .map(|(c, v)| {
                        if v.value.is_none() {
                            format!("{} IS NULL", d.quote_ident(c))
                        } else {
                            format!("{} = {}", d.quote_ident(c), render_val(v))
                        }
                    })
                    .collect();
                out.push_str(&format!(
                    "DELETE FROM {} WHERE {};\n",
                    d.quote_qualified(schema, table),
                    wheres.join(" AND ")
                ));
            }
        }
    }
    out.push_str("COMMIT;");
    out
}

pub fn commit_staged_mutations(conn: &mut Connection, mutations: &[StagedMutation]) -> Result<u64> {
    if mutations.is_empty() {
        return Ok(0);
    }

    let tx = conn
        .transaction()
        .map_err(|e| QuerynError::Query(format!("BEGIN TRANSACTION failed: {e}")))?;

    for (idx, m) in mutations.iter().enumerate() {
        let (sql, values) = build_parameterized_sql(m);
        let affected = tx
            .execute(&sql, rusqlite::params_from_iter(values.iter()))
            .map_err(|e| {
                QuerynError::Query(format!(
                    "Staged change #{} failed (rolled back): {e}",
                    idx + 1
                ))
            })?;
        if matches!(
            m,
            StagedMutation::Update { .. } | StagedMutation::Delete { .. }
        ) && affected == 0
        {
            return Err(QuerynError::Query(format!(
                "Staged change #{} matched 0 rows (row may have been modified or deleted; rolled back).",
                idx + 1
            )));
        }
    }

    tx.commit()
        .map_err(|e| QuerynError::Query(format!("COMMIT failed: {e}")))?;
    Ok(mutations.len() as u64)
}
