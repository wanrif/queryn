//! Parameterized transactional staged mutations for MySQL / MariaDB.

use mysql_async::prelude::Queryable as _;
use mysql_async::{Conn, Params, Value};
use queryn_core::{DriverDialect, QuerynError, Result, StagedMutation, TypedParam};

fn typed_param_to_mysql_value(p: &TypedParam) -> Value {
    let Some(raw) = p.value.as_deref() else {
        return Value::NULL;
    };
    let lower = p.pg_type.trim().to_ascii_lowercase();
    if (lower.contains("blob") || lower.contains("binary"))
        && let Some(hex) = raw.strip_prefix("\\x")
        && let Some(bytes) = decode_hex(hex)
    {
        return Value::Bytes(bytes);
    }
    Value::Bytes(raw.as_bytes().to_vec())
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().as_chunks::<2>().0 {
        let hi = match pair[0] {
            b'0'..=b'9' => pair[0] - b'0',
            b'a'..=b'f' => pair[0] - b'a' + 10,
            b'A'..=b'F' => pair[0] - b'A' + 10,
            _ => return None,
        };
        let lo = match pair[1] {
            b'0'..=b'9' => pair[1] - b'0',
            b'a'..=b'f' => pair[1] - b'a' + 10,
            b'A'..=b'F' => pair[1] - b'A' + 10,
            _ => return None,
        };
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn build_parameterized_sql(mutation: &StagedMutation) -> (String, Vec<Value>) {
    let d = DriverDialect::mysql();
    let mut params = Vec::new();
    let mut push_param = |p: &TypedParam| -> String {
        if p.value.is_none() {
            "NULL".to_string()
        } else {
            params.push(typed_param_to_mysql_value(p));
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
            (
                format!(
                    "UPDATE {} SET {} WHERE {}",
                    d.quote_qualified(schema, table),
                    sets.join(", "),
                    wheres.join(" AND ")
                ),
                params,
            )
        }
        StagedMutation::Insert {
            schema,
            table,
            columns,
        } => {
            let qual = d.quote_qualified(schema, table);
            if columns.is_empty() {
                return (format!("INSERT INTO {qual} () VALUES ()"), params);
            }
            let cols: Vec<String> = columns.iter().map(|(c, _)| d.quote_ident(c)).collect();
            let vals: Vec<String> = columns.iter().map(|(_, v)| push_param(v)).collect();
            (
                format!(
                    "INSERT INTO {qual} ({}) VALUES ({})",
                    cols.join(", "),
                    vals.join(", ")
                ),
                params,
            )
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
            (
                format!(
                    "DELETE FROM {} WHERE {}",
                    d.quote_qualified(schema, table),
                    wheres.join(" AND ")
                ),
                params,
            )
        }
    }
}

pub fn preview_transaction_sql(mutations: &[StagedMutation]) -> String {
    let d = DriverDialect::mysql();
    let render_val = |p: &TypedParam| -> String {
        match &p.value {
            None => "NULL".to_string(),
            Some(v) => d.quote_literal(v),
        }
    };

    let mut out = String::from("START TRANSACTION;\n");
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
                    out.push_str(&format!("INSERT INTO {qual} () VALUES ();\n"));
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

pub async fn commit_staged_mutations(conn: &mut Conn, mutations: &[StagedMutation]) -> Result<u64> {
    if mutations.is_empty() {
        return Ok(0);
    }

    conn.query_drop("START TRANSACTION")
        .await
        .map_err(|e| QuerynError::Query(format!("START TRANSACTION failed: {e}")))?;

    for (idx, m) in mutations.iter().enumerate() {
        let (sql, vals) = build_parameterized_sql(m);
        if let Err(err) = conn.exec_drop(&sql, Params::Positional(vals)).await {
            let _ = conn.query_drop("ROLLBACK").await;
            return Err(QuerynError::Query(format!(
                "Staged change #{} failed (rolled back): {err}",
                idx + 1
            )));
        }
        if matches!(
            m,
            StagedMutation::Update { .. } | StagedMutation::Delete { .. }
        ) && conn.affected_rows() == 0
        {
            let _ = conn.query_drop("ROLLBACK").await;
            return Err(QuerynError::Query(format!(
                "Staged change #{} matched 0 rows (rolled back).",
                idx + 1
            )));
        }
    }

    conn.query_drop("COMMIT")
        .await
        .map_err(|e| QuerynError::Query(format!("COMMIT failed: {e}")))?;
    Ok(mutations.len() as u64)
}
