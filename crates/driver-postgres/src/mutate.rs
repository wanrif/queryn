//! Staged cell/row mutations executed atomically in a single PostgreSQL transaction
//! using parameterized `$N::<pg_type>` casts so `bytea`, `jsonb`, arrays, and `numeric`
//! edits work safely without SQL injection or string-literal corruption.

use queryn_core::{QuerynError, Result};
pub use queryn_core::{StagedMutation, TypedParam};

use crate::{PgConnection, format_pg_error};

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn quote_sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Convert a `tokio_postgres::types::Type::name()` (e.g. `"_text"`, `"int4"`, `"timestamptz"`)
/// into a valid PostgreSQL SQL cast expression (e.g. `"text[]"`, `"int4"`, `"timestamptz"`).
pub fn pg_type_cast_name(raw_type: &str) -> String {
    let trimmed = raw_type.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
        return "text".to_string();
    }
    if let Some(elem) = trimmed.strip_prefix('_')
        && !elem.is_empty()
    {
        return format!("{}[]", sanitize_type_ident(elem));
    }
    sanitize_type_ident(trimmed)
}

fn sanitize_type_ident(ty: &str) -> String {
    // Allow standard SQL type characters (letters, digits, underscore, space, [], (), comma).
    let clean: String = ty
        .chars()
        .filter(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | '[' | ']' | '(' | ')' | ',' | '"')
        })
        .collect();
    if clean.is_empty() {
        "text".to_string()
    } else {
        clean
    }
}

/// PostgreSQL SQL rendering helpers for [`StagedMutation`].
pub trait PgMutationExt {
    fn to_parameterized_sql(&self) -> (String, Vec<Option<String>>);
    fn preview_sql(&self) -> String;
}

impl PgMutationExt for StagedMutation {
    /// Build a parameterized SQL statement (`$1::<type>`, ...) and its corresponding
    /// `Option<String>` parameter list for `tokio_postgres::Client::execute`.
    fn to_parameterized_sql(&self) -> (String, Vec<Option<String>>) {
        let mut params: Vec<Option<String>> = Vec::new();
        let mut push_param = |p: &TypedParam| -> String {
            let cast = pg_type_cast_name(&p.pg_type);
            match &p.value {
                None => format!("NULL::{cast}"),
                Some(v) => {
                    params.push(Some(v.clone()));
                    let idx = params.len();
                    format!("(${idx}::text)::{cast}")
                }
            }
        };

        match self {
            StagedMutation::Update {
                schema,
                table,
                assignments,
                predicates,
            } => {
                let sets: Vec<String> = assignments
                    .iter()
                    .map(|(col, val)| format!("{} = {}", quote_ident(col), push_param(val)))
                    .collect();
                let wheres: Vec<String> = predicates
                    .iter()
                    .map(|(col, val)| {
                        if val.value.is_none() {
                            format!("{} IS NULL", quote_ident(col))
                        } else {
                            format!("{} = {}", quote_ident(col), push_param(val))
                        }
                    })
                    .collect();
                let sql = format!(
                    "UPDATE {}.{} SET {} WHERE {}",
                    quote_ident(schema),
                    quote_ident(table),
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
                let qualified = format!("{}.{}", quote_ident(schema), quote_ident(table));
                if columns.is_empty() {
                    return (format!("INSERT INTO {qualified} DEFAULT VALUES"), params);
                }
                let col_names: Vec<String> = columns.iter().map(|(c, _)| quote_ident(c)).collect();
                let val_exprs: Vec<String> = columns.iter().map(|(_, v)| push_param(v)).collect();
                let sql = format!(
                    "INSERT INTO {qualified} ({}) VALUES ({})",
                    col_names.join(", "),
                    val_exprs.join(", ")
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
                            format!("{} IS NULL", quote_ident(col))
                        } else {
                            format!("{} = {}", quote_ident(col), push_param(val))
                        }
                    })
                    .collect();
                let sql = format!(
                    "DELETE FROM {}.{} WHERE {}",
                    quote_ident(schema),
                    quote_ident(table),
                    wheres.join(" AND ")
                );
                (sql, params)
            }
        }
    }

    /// Render a human-readable SQL preview statement (for display & clipboard copy).
    fn preview_sql(&self) -> String {
        let render_val = |p: &TypedParam| -> String {
            let cast = pg_type_cast_name(&p.pg_type);
            match &p.value {
                None => "NULL".to_string(),
                Some(v) => format!("{}::{cast}", quote_sql_string(v)),
            }
        };

        match self {
            StagedMutation::Update {
                schema,
                table,
                assignments,
                predicates,
            } => {
                let sets: Vec<String> = assignments
                    .iter()
                    .map(|(c, v)| format!("{} = {}", quote_ident(c), render_val(v)))
                    .collect();
                let wheres: Vec<String> = predicates
                    .iter()
                    .map(|(c, v)| {
                        if v.value.is_none() {
                            format!("{} IS NULL", quote_ident(c))
                        } else {
                            format!("{} = {}", quote_ident(c), render_val(v))
                        }
                    })
                    .collect();
                format!(
                    "UPDATE {}.{} SET {} WHERE {};",
                    quote_ident(schema),
                    quote_ident(table),
                    sets.join(", "),
                    wheres.join(" AND ")
                )
            }
            StagedMutation::Insert {
                schema,
                table,
                columns,
            } => {
                let qualified = format!("{}.{}", quote_ident(schema), quote_ident(table));
                if columns.is_empty() {
                    return format!("INSERT INTO {qualified} DEFAULT VALUES;");
                }
                let cols: Vec<String> = columns.iter().map(|(c, _)| quote_ident(c)).collect();
                let vals: Vec<String> = columns.iter().map(|(_, v)| render_val(v)).collect();
                format!(
                    "INSERT INTO {qualified} ({}) VALUES ({});",
                    cols.join(", "),
                    vals.join(", ")
                )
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
                            format!("{} IS NULL", quote_ident(c))
                        } else {
                            format!("{} = {}", quote_ident(c), render_val(v))
                        }
                    })
                    .collect();
                format!(
                    "DELETE FROM {}.{} WHERE {};",
                    quote_ident(schema),
                    quote_ident(table),
                    wheres.join(" AND ")
                )
            }
        }
    }
}

/// Render a full transactional SQL preview (`BEGIN; ... COMMIT;`) for a batch of staged mutations.
pub fn preview_transaction_sql(mutations: &[StagedMutation]) -> String {
    let mut lines = Vec::with_capacity(mutations.len() + 2);
    lines.push("BEGIN;".to_string());
    for m in mutations {
        lines.push(m.preview_sql());
    }
    lines.push("COMMIT;".to_string());
    lines.join("\n")
}

impl PgConnection {
    /// Commit a batch of [`StagedMutation`]s atomically inside a single PostgreSQL transaction.
    /// Rolls back automatically if any statement fails.
    pub async fn commit_staged_mutations(&self, mutations: &[StagedMutation]) -> Result<usize> {
        if mutations.is_empty() {
            return Ok(0);
        }

        self.client()
            .batch_execute("BEGIN;")
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        for mutation in mutations {
            let (sql, params) = mutation.to_parameterized_sql();
            let param_refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = params
                .iter()
                .map(|p| p as &(dyn tokio_postgres::types::ToSql + Sync))
                .collect();

            if let Err(err) = self.client().execute(&sql, &param_refs).await {
                let _ = self.client().batch_execute("ROLLBACK;").await;
                return Err(QuerynError::Query(format_pg_error(&err)));
            }
        }

        self.client()
            .batch_execute("COMMIT;")
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        Ok(mutations.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pg_type_cast_name_converts_internal_array_types() {
        assert_eq!(pg_type_cast_name("_text"), "text[]");
        assert_eq!(pg_type_cast_name("_int4"), "int4[]");
        assert_eq!(pg_type_cast_name("jsonb"), "jsonb");
        assert_eq!(pg_type_cast_name("bytea"), "bytea");
        assert_eq!(pg_type_cast_name("unknown"), "text");
    }

    #[test]
    fn staged_update_uses_parameterized_typed_casts() {
        let m = StagedMutation::Update {
            schema: "public".into(),
            table: "items".into(),
            assignments: vec![
                (
                    "payload".into(),
                    TypedParam {
                        value: Some("{\"a\":1}".into()),
                        pg_type: "jsonb".into(),
                    },
                ),
                (
                    "raw".into(),
                    TypedParam {
                        value: Some("\\xdeadbeef".into()),
                        pg_type: "bytea".into(),
                    },
                ),
                (
                    "tags".into(),
                    TypedParam {
                        value: Some("{alpha,beta}".into()),
                        pg_type: "_text".into(),
                    },
                ),
            ],
            predicates: vec![(
                "id".into(),
                TypedParam {
                    value: Some("42".into()),
                    pg_type: "int8".into(),
                },
            )],
        };

        let (sql, params) = m.to_parameterized_sql();
        assert_eq!(
            sql,
            "UPDATE \"public\".\"items\" SET \"payload\" = ($1::text)::jsonb, \"raw\" = ($2::text)::bytea, \"tags\" = ($3::text)::text[] WHERE \"id\" = ($4::text)::int8"
        );
        assert_eq!(params.len(), 4);
        assert_eq!(params[0].as_deref(), Some("{\"a\":1}"));
        assert_eq!(params[1].as_deref(), Some("\\xdeadbeef"));
        assert_eq!(params[2].as_deref(), Some("{alpha,beta}"));
        assert_eq!(params[3].as_deref(), Some("42"));
    }

    #[test]
    fn preview_transaction_wraps_begin_and_commit() {
        let preview = preview_transaction_sql(&[
            StagedMutation::Insert {
                schema: "public".into(),
                table: "t".into(),
                columns: vec![],
            },
            StagedMutation::Delete {
                schema: "public".into(),
                table: "t".into(),
                predicates: vec![(
                    "id".into(),
                    TypedParam {
                        value: Some("1".into()),
                        pg_type: "int4".into(),
                    },
                )],
            },
        ]);
        assert!(preview.starts_with("BEGIN;\n"));
        assert!(preview.contains("INSERT INTO \"public\".\"t\" DEFAULT VALUES;"));
        assert!(preview.contains("DELETE FROM \"public\".\"t\" WHERE \"id\" = '1'::int4;"));
        assert!(preview.ends_with("\nCOMMIT;"));
    }
}
