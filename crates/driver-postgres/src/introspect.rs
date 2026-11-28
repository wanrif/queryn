use std::collections::{BTreeMap, HashSet};

use queryn_core::{
    ColumnMeta, ConstraintMeta, DbObjectInfo, ErdGraph, ErdTableNode, ForeignKeyEdge, IndexMeta,
    ObjectKind, QuerynError, Result, SchemaInfo,
};

use crate::{PgConnection, format_pg_error};

/// SQL query for listing non-template databases from `pg_catalog`.
pub const SQL_LIST_DATABASES: &str = "
SELECT datname
FROM pg_catalog.pg_database
WHERE datistemplate = false
ORDER BY datname
";

/// SQL query for listing schemas from `pg_catalog`, putting `public` and user schemas first,
/// followed by `information_schema` and `pg_catalog` (excluding internal temp/toast namespaces).
pub const SQL_LIST_SCHEMAS: &str = "
SELECT nspname
FROM pg_catalog.pg_namespace
WHERE nspname NOT LIKE 'pg_toast%'
  AND nspname NOT LIKE 'pg_temp%'
ORDER BY CASE
    WHEN nspname = 'public' THEN 0
    WHEN nspname NOT IN ('information_schema', 'pg_catalog') AND nspname NOT LIKE 'pg_%' THEN 1
    WHEN nspname = 'information_schema' THEN 2
    WHEN nspname = 'pg_catalog' THEN 3
    ELSE 4
END, nspname
";

/// SQL query for listing tables/views/materialized views in a schema via `pg_catalog`.
pub const SQL_LIST_RELATIONS: &str = "
SELECT c.relname,
       CASE WHEN c.reltuples < 0 THEN NULL ELSE c.reltuples::bigint END AS estimated_rows
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = $1
  AND c.relkind = ANY($2::\"char\"[])
ORDER BY c.relname
";

/// SQL query for listing functions in a schema via `pg_catalog`.
pub const SQL_LIST_FUNCTIONS: &str = "
SELECT p.proname,
       pg_catalog.pg_get_function_identity_arguments(p.oid) AS args
FROM pg_catalog.pg_proc p
JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
WHERE n.nspname = $1
ORDER BY p.proname, args
";

/// SQL query for listing columns with type, nullability, PK, FK, and default via `pg_catalog`.
pub const SQL_LIST_COLUMNS: &str = "
SELECT a.attname AS column_name,
       pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type,
       NOT a.attnotnull AS is_nullable,
       EXISTS (
           SELECT 1
           FROM pg_catalog.pg_constraint con
           WHERE con.conrelid = c.oid
             AND con.contype = 'p'
             AND a.attnum = ANY(con.conkey)
       ) AS is_pk,
       fk.target AS fk_target,
       pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_value
FROM pg_catalog.pg_attribute a
JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
LEFT JOIN LATERAL (
    SELECT fn.nspname || '.' || fc.relname || '.' || fa.attname AS target
    FROM pg_catalog.pg_constraint con
    JOIN pg_catalog.pg_class fc ON fc.oid = con.confrelid
    JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace
    JOIN pg_catalog.pg_attribute fa
      ON fa.attrelid = con.confrelid
     AND fa.attnum = con.confkey[array_position(con.conkey, a.attnum)]
    WHERE con.conrelid = c.oid
      AND con.contype = 'f'
      AND a.attnum = ANY(con.conkey)
    LIMIT 1
) fk ON true
WHERE n.nspname = $1
  AND c.relname = $2
  AND a.attnum > 0
  AND NOT a.attisdropped
ORDER BY a.attnum
";

/// SQL query for listing indexes on a table via `pg_catalog` (including access method,
/// partial-index predicate, and full `CREATE INDEX` definition).
pub const SQL_LIST_INDEXES: &str = "
SELECT ic.relname AS index_name,
       i.indisunique,
       i.indisprimary,
       COALESCE(
           ARRAY(
               SELECT a.attname
               FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord)
               JOIN pg_catalog.pg_attribute a
                 ON a.attrelid = c.oid AND a.attnum = k.attnum
               ORDER BY k.ord
           ),
           ARRAY[]::text[]
       ) AS columns,
       am.amname AS method,
       pg_catalog.pg_get_expr(i.indpred, i.indrelid) AS predicate,
       pg_catalog.pg_get_indexdef(i.indexrelid) AS definition
FROM pg_catalog.pg_index i
JOIN pg_catalog.pg_class c ON c.oid = i.indrelid
JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid
JOIN pg_catalog.pg_am am ON am.oid = ic.relam
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = $1
  AND c.relname = $2
ORDER BY i.indisprimary DESC, ic.relname
";

/// SQL query listing user triggers on a table via `pg_catalog`.
pub const SQL_LIST_TRIGGERS: &str = "
SELECT t.tgname,
       pg_catalog.pg_get_triggerdef(t.oid, true) AS definition
FROM pg_catalog.pg_trigger t
JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = $1
  AND c.relname = $2
  AND NOT t.tgisinternal
ORDER BY t.tgname
";

/// SQL query for listing table constraints via `pg_catalog`.
pub const SQL_LIST_CONSTRAINTS: &str = "
SELECT con.conname,
       CASE con.contype
           WHEN 'p' THEN 'PRIMARY KEY'
           WHEN 'f' THEN 'FOREIGN KEY'
           WHEN 'u' THEN 'UNIQUE'
           WHEN 'c' THEN 'CHECK'
           WHEN 'x' THEN 'EXCLUDE'
           ELSE con.contype::text
       END AS kind,
       pg_catalog.pg_get_constraintdef(con.oid) AS definition
FROM pg_catalog.pg_constraint con
JOIN pg_catalog.pg_class c ON c.oid = con.conrelid
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = $1
  AND c.relname = $2
ORDER BY con.contype, con.conname
";

/// SQL query fetching all tables and their columns in a schema in a single round-trip for ERD.
pub const SQL_ERD_SCHEMA_COLUMNS: &str = "
SELECT c.relname AS table_name,
       a.attname AS column_name,
       pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type,
       NOT a.attnotnull AS is_nullable,
       EXISTS (
           SELECT 1
           FROM pg_catalog.pg_constraint con
           WHERE con.conrelid = c.oid
             AND con.contype = 'p'
             AND a.attnum = ANY(con.conkey)
       ) AS is_pk,
       EXISTS (
           SELECT 1
           FROM pg_catalog.pg_constraint con
           WHERE con.conrelid = c.oid
             AND con.contype = 'f'
             AND a.attnum = ANY(con.conkey)
       ) AS is_fk
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
WHERE n.nspname = $1
  AND c.relkind IN ('r', 'p')
  AND a.attnum > 0
  AND NOT a.attisdropped
ORDER BY c.relname, a.attnum
";

/// SQL query fetching all foreign-key edges in a schema for ERD.
pub const SQL_ERD_SCHEMA_FOREIGN_KEYS: &str = "
SELECT con.conname AS constraint_name,
       fn.nspname AS from_schema,
       fc.relname AS from_table,
       fa.attname AS from_column,
       tn.nspname AS to_schema,
       tc.relname AS to_table,
       ta.attname AS to_column
FROM pg_catalog.pg_constraint con
JOIN pg_catalog.pg_class fc ON fc.oid = con.conrelid
JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace
JOIN pg_catalog.pg_class tc ON tc.oid = con.confrelid
JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace
JOIN LATERAL unnest(con.conkey, con.confkey) AS cols(from_attnum, to_attnum) ON true
JOIN pg_catalog.pg_attribute fa ON fa.attrelid = con.conrelid AND fa.attnum = cols.from_attnum
JOIN pg_catalog.pg_attribute ta ON ta.attrelid = con.confrelid AND ta.attnum = cols.to_attnum
WHERE con.contype = 'f'
  AND (fn.nspname = $1 OR tn.nspname = $1)
ORDER BY fc.relname, con.conname
";

/// SQL query listing dependent objects for a relation (table/view/mview/index) via `pg_depend`.
pub const SQL_LIST_RELATION_DEPENDENTS: &str = "
SELECT DISTINCT
    CASE d.classid
        WHEN 'pg_catalog.pg_rewrite'::regclass THEN 'view/rule on ' || COALESCE(ev_c.relname, d.objid::text)
        WHEN 'pg_catalog.pg_constraint'::regclass THEN 'constraint ' || COALESCE(con.conname, d.objid::text)
        WHEN 'pg_catalog.pg_class'::regclass THEN 'relation ' || COALESCE(dep_c.relname, d.objid::text)
        WHEN 'pg_catalog.pg_trigger'::regclass THEN 'trigger ' || COALESCE(tr.tgname, d.objid::text)
        ELSE pg_catalog.pg_describe_object(d.classid, d.objid, d.objsubid)
    END AS dependent_desc
FROM pg_catalog.pg_depend d
JOIN pg_catalog.pg_class c ON c.oid = d.refobjid
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
LEFT JOIN pg_catalog.pg_rewrite rw ON d.classid = 'pg_catalog.pg_rewrite'::regclass AND rw.oid = d.objid
LEFT JOIN pg_catalog.pg_class ev_c ON ev_c.oid = rw.ev_class
LEFT JOIN pg_catalog.pg_constraint con ON d.classid = 'pg_catalog.pg_constraint'::regclass AND con.oid = d.objid
LEFT JOIN pg_catalog.pg_class dep_c ON d.classid = 'pg_catalog.pg_class'::regclass AND dep_c.oid = d.objid
LEFT JOIN pg_catalog.pg_trigger tr ON d.classid = 'pg_catalog.pg_trigger'::regclass AND tr.oid = d.objid
WHERE n.nspname = $1
  AND c.relname = $2
  AND d.deptype IN ('n', 'a')
  AND d.objid <> c.oid
  AND (ev_c.oid IS NULL OR ev_c.oid <> c.oid)
  AND (con.conrelid IS NULL OR con.conrelid <> c.oid)
ORDER BY 1
LIMIT 50
";

/// SQL query listing objects contained in a schema (for Drop Schema dependency preview).
pub const SQL_LIST_SCHEMA_OBJECTS_SUMMARY: &str = "
SELECT CASE c.relkind
           WHEN 'r' THEN 'table '
           WHEN 'p' THEN 'partitioned table '
           WHEN 'v' THEN 'view '
           WHEN 'm' THEN 'materialized view '
           WHEN 'S' THEN 'sequence '
           ELSE 'object '
       END || c.relname AS obj_desc
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = $1
  AND c.relkind IN ('r', 'p', 'v', 'm', 'S')
ORDER BY c.relkind, c.relname
LIMIT 50
";

impl PgConnection {
    /// List objects depending on a relation (`object_name = Some(...)`) or contained in a schema
    /// (`object_name = None`) via `pg_catalog.pg_depend` / `pg_class`.
    pub async fn list_dependents(
        &self,
        schema: &str,
        object_name: Option<&str>,
    ) -> Result<Vec<String>> {
        let rows = match object_name {
            Some(obj) => self
                .client()
                .query(SQL_LIST_RELATION_DEPENDENTS, &[&schema, &obj])
                .await
                .map_err(|e| QuerynError::Query(format_pg_error(&e)))?,
            None => self
                .client()
                .query(SQL_LIST_SCHEMA_OBJECTS_SUMMARY, &[&schema])
                .await
                .map_err(|e| QuerynError::Query(format_pg_error(&e)))?,
        };
        Ok(rows
            .into_iter()
            .filter_map(|r| r.try_get::<_, String>(0).ok())
            .collect())
    }

    pub async fn list_databases(&self) -> Result<Vec<String>> {
        let rows = self
            .client()
            .query(SQL_LIST_DATABASES, &[])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
        Ok(rows.into_iter().map(|r| r.get::<_, String>(0)).collect())
    }

    pub async fn list_schemas(&self) -> Result<Vec<SchemaInfo>> {
        let rows = self
            .client()
            .query(SQL_LIST_SCHEMAS, &[])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
        Ok(rows
            .into_iter()
            .map(|r| SchemaInfo {
                name: r.get::<_, String>(0),
            })
            .collect())
    }

    pub async fn list_objects(
        &self,
        schema: &str,
        kind: ObjectKind,
    ) -> Result<Vec<DbObjectInfo>> {
        if kind == ObjectKind::Function {
            let rows = self
                .client()
                .query(SQL_LIST_FUNCTIONS, &[&schema])
                .await
                .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
            return Ok(rows
                .into_iter()
                .map(|r| {
                    let name: String = r.get(0);
                    let args: String = r.get(1);
                    DbObjectInfo {
                        schema: schema.to_string(),
                        name,
                        kind,
                        estimated_rows: None,
                        signature: Some(format!("({args})")),
                    }
                })
                .collect());
        }

        let relkinds: Vec<i8> = match kind {
            ObjectKind::Table => vec![b'r' as i8, b'p' as i8],
            ObjectKind::View => vec![b'v' as i8],
            ObjectKind::MaterializedView => vec![b'm' as i8],
            ObjectKind::Function => unreachable!(),
        };

        let rows = self
            .client()
            .query(SQL_LIST_RELATIONS, &[&schema, &relkinds])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        Ok(rows
            .into_iter()
            .map(|r| DbObjectInfo {
                schema: schema.to_string(),
                name: r.get(0),
                kind,
                estimated_rows: r.get(1),
                signature: None,
            })
            .collect())
    }

    pub async fn list_columns(&self, schema: &str, object: &str) -> Result<Vec<ColumnMeta>> {
        let rows = self
            .client()
            .query(SQL_LIST_COLUMNS, &[&schema, &object])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        Ok(rows
            .into_iter()
            .map(|r| {
                let fk_target: Option<String> = r.get(4);
                ColumnMeta {
                    name: r.get(0),
                    data_type: r.get(1),
                    is_nullable: r.get(2),
                    is_primary_key: r.get(3),
                    is_foreign_key: fk_target.is_some(),
                    foreign_target: fk_target,
                    default_value: r.get(5),
                }
            })
            .collect())
    }

    pub async fn list_indexes(&self, schema: &str, table: &str) -> Result<Vec<IndexMeta>> {
        let rows = self
            .client()
            .query(SQL_LIST_INDEXES, &[&schema, &table])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        Ok(rows
            .into_iter()
            .map(|r| IndexMeta {
                name: r.get(0),
                is_unique: r.get(1),
                is_primary: r.get(2),
                columns: r.get(3),
                method: r.get(4),
                predicate: r.get(5),
                definition: r.get(6),
            })
            .collect())
    }

    /// Fetch user triggers `(name, CREATE TRIGGER definition)` on a table.
    pub async fn list_triggers(&self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let rows = self
            .client()
            .query(SQL_LIST_TRIGGERS, &[&schema, &table])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
            .collect())
    }

    /// Generate / fetch the PostgreSQL DDL for a table, view, materialized view, function,
    /// index, or trigger using `pg_catalog` helper functions.
    pub async fn get_object_ddl(
        &self,
        kind: &str,
        schema: &str,
        name: &str,
    ) -> Result<String> {
        let q_schema = format!("\"{}\"", schema.replace('"', "\"\""));
        let q_name = format!("\"{}\"", name.replace('"', "\"\""));
        let qualified = format!("{q_schema}.{q_name}");

        match kind {
            "table" => {
                let cols = self.list_columns(schema, name).await?;
                let cons = self.list_constraints(schema, name).await?;
                let idxs = self.list_indexes(schema, name).await?;
                let triggers = self.list_triggers(schema, name).await?;

                let mut items = Vec::new();
                for col in &cols {
                    let q_col = format!("\"{}\"", col.name.replace('"', "\"\""));
                    let mut line = format!("    {q_col} {}", col.data_type);
                    if !col.is_nullable {
                        line.push_str(" NOT NULL");
                    }
                    if let Some(def) = &col.default_value {
                        line.push_str(&format!(" DEFAULT {def}"));
                    }
                    items.push(line);
                }
                for con in &cons {
                    let q_con = format!("\"{}\"", con.name.replace('"', "\"\""));
                    items.push(format!("    CONSTRAINT {q_con} {}", con.definition));
                }

                let mut ddl = format!("CREATE TABLE {qualified} (\n{}\n);\n", items.join(",\n"));
                let extra_idxs: Vec<&IndexMeta> = idxs.iter().filter(|i| !i.is_primary).collect();
                if !extra_idxs.is_empty() {
                    ddl.push_str("\n-- Indexes\n");
                    for idx in extra_idxs {
                        if !idx.definition.is_empty() {
                            ddl.push_str(&idx.definition);
                            ddl.push_str(";\n");
                        }
                    }
                }
                if !triggers.is_empty() {
                    ddl.push_str("\n-- Triggers\n");
                    for (_, def) in triggers {
                        ddl.push_str(&def);
                        ddl.push_str(";\n");
                    }
                }
                Ok(ddl)
            }
            "view" => {
                let row = self
                    .client()
                    .query_one(
                        "SELECT pg_catalog.pg_get_viewdef(c.oid, true) \
                         FROM pg_catalog.pg_class c \
                         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND c.relname = $2",
                        &[&schema, &name],
                    )
                    .await
                    .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
                let body: String = row.get(0);
                Ok(format!("CREATE OR REPLACE VIEW {qualified} AS\n{body}\n"))
            }
            "mview" => {
                let row = self
                    .client()
                    .query_one(
                        "SELECT pg_catalog.pg_get_viewdef(c.oid, true) \
                         FROM pg_catalog.pg_class c \
                         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND c.relname = $2",
                        &[&schema, &name],
                    )
                    .await
                    .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
                let body: String = row.get(0);
                let mut ddl = format!(
                    "CREATE MATERIALIZED VIEW {qualified} AS\n{}\nWITH DATA;\n",
                    body.trim_end_matches(';').trim()
                );
                let idxs = self.list_indexes(schema, name).await.unwrap_or_default();
                if !idxs.is_empty() {
                    ddl.push_str("\n-- Indexes\n");
                    for idx in idxs {
                        if !idx.definition.is_empty() {
                            ddl.push_str(&idx.definition);
                            ddl.push_str(";\n");
                        }
                    }
                }
                Ok(ddl)
            }
            "function" => {
                let rows = self
                    .client()
                    .query(
                        "SELECT pg_catalog.pg_get_functiondef(p.oid) \
                         FROM pg_catalog.pg_proc p \
                         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                         WHERE n.nspname = $1 AND p.proname = $2 \
                         ORDER BY p.oid",
                        &[&schema, &name],
                    )
                    .await
                    .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
                if rows.is_empty() {
                    return Err(QuerynError::Query(format!(
                        "Function {qualified} not found."
                    )));
                }
                let defs: Vec<String> = rows
                    .into_iter()
                    .map(|r| format!("{};\n", r.get::<_, String>(0).trim_end_matches(';')))
                    .collect();
                Ok(defs.join("\n"))
            }
            "index" => {
                let row = self
                    .client()
                    .query_one(
                        "SELECT pg_catalog.pg_get_indexdef(c.oid) \
                         FROM pg_catalog.pg_class c \
                         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('i', 'I')",
                        &[&schema, &name],
                    )
                    .await
                    .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
                let def: String = row.get(0);
                Ok(format!("{def};\n"))
            }
            "trigger" => {
                let rows = self
                    .client()
                    .query(
                        "SELECT pg_catalog.pg_get_triggerdef(t.oid, true) \
                         FROM pg_catalog.pg_trigger t \
                         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
                         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND t.tgname = $2 AND NOT t.tgisinternal",
                        &[&schema, &name],
                    )
                    .await
                    .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
                let defs: Vec<String> = rows
                    .into_iter()
                    .map(|r| format!("{};\n", r.get::<_, String>(0)))
                    .collect();
                Ok(defs.join("\n"))
            }
            other => Err(QuerynError::Query(format!(
                "DDL viewer not supported for object kind '{other}'"
            ))),
        }
    }

    pub async fn list_constraints(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ConstraintMeta>> {
        let rows = self
            .client()
            .query(SQL_LIST_CONSTRAINTS, &[&schema, &table])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        Ok(rows
            .into_iter()
            .map(|r| ConstraintMeta {
                name: r.get(0),
                kind: r.get(1),
                definition: r.get(2),
            })
            .collect())
    }

    /// Introspect tables, columns, and foreign-key relationships in a schema for ERD display.
    ///
    /// When `focus_table` is `Some(name)`, returns that table plus all tables directly connected
    /// via incoming or outgoing foreign keys.
    pub async fn introspect_erd(
        &self,
        schema: &str,
        focus_table: Option<&str>,
    ) -> Result<ErdGraph> {
        let col_rows = self
            .client()
            .query(SQL_ERD_SCHEMA_COLUMNS, &[&schema])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        let mut table_cols: BTreeMap<String, Vec<ColumnMeta>> = BTreeMap::new();
        for r in col_rows {
            let table_name: String = r.get(0);
            table_cols.entry(table_name).or_default().push(ColumnMeta {
                name: r.get(1),
                data_type: r.get(2),
                is_nullable: r.get(3),
                is_primary_key: r.get(4),
                is_foreign_key: r.get(5),
                foreign_target: None,
                default_value: None,
            });
        }

        let fk_rows = self
            .client()
            .query(SQL_ERD_SCHEMA_FOREIGN_KEYS, &[&schema])
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        let all_edges: Vec<ForeignKeyEdge> = fk_rows
            .into_iter()
            .map(|r| ForeignKeyEdge {
                constraint_name: r.get(0),
                from_schema: r.get(1),
                from_table: r.get(2),
                from_column: r.get(3),
                to_schema: r.get(4),
                to_table: r.get(5),
                to_column: r.get(6),
            })
            .collect();

        let (tables, edges) = if let Some(focus) = focus_table {
            let mut included: HashSet<String> = HashSet::new();
            included.insert(focus.to_string());

            let filtered_edges: Vec<ForeignKeyEdge> = all_edges
                .into_iter()
                .filter(|e| {
                    (e.from_schema == schema && e.from_table == focus)
                        || (e.to_schema == schema && e.to_table == focus)
                })
                .collect();

            for e in &filtered_edges {
                if e.from_schema == schema {
                    included.insert(e.from_table.clone());
                }
                if e.to_schema == schema {
                    included.insert(e.to_table.clone());
                }
            }

            let mut nodes: Vec<ErdTableNode> = table_cols
                .into_iter()
                .filter(|(name, _)| included.contains(name))
                .map(|(name, columns)| ErdTableNode {
                    schema: schema.to_string(),
                    name,
                    columns,
                })
                .collect();

            // Put the focused table first so it sits at the center/top-left of the layout.
            nodes.sort_by(|a, b| {
                let a_focus = a.name == focus;
                let b_focus = b.name == focus;
                b_focus.cmp(&a_focus).then_with(|| a.name.cmp(&b.name))
            });

            (nodes, filtered_edges)
        } else {
            let nodes: Vec<ErdTableNode> = table_cols
                .into_iter()
                .map(|(name, columns)| ErdTableNode {
                    schema: schema.to_string(),
                    name,
                    columns,
                })
                .collect();
            let same_schema_edges: Vec<ForeignKeyEdge> = all_edges
                .into_iter()
                .filter(|e| e.from_schema == schema && e.to_schema == schema)
                .collect();
            (nodes, same_schema_edges)
        };

        Ok(ErdGraph {
            schema: schema.to_string(),
            focus_table: focus_table.map(str::to_string),
            tables,
            edges,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn introspection_queries_use_pg_catalog_and_parameters() {
        assert!(SQL_LIST_DATABASES.contains("pg_catalog.pg_database"));
        assert!(SQL_LIST_SCHEMAS.contains("pg_catalog.pg_namespace"));
        assert!(SQL_LIST_SCHEMAS.contains("WHERE nspname NOT LIKE 'pg_toast%'"));
        assert!(!SQL_LIST_SCHEMAS.contains("nspname <> 'information_schema'"));
        assert!(SQL_LIST_RELATIONS.contains("pg_catalog.pg_class"));
        assert!(SQL_LIST_RELATIONS.contains("$1"));
        assert!(SQL_LIST_FUNCTIONS.contains("pg_catalog.pg_proc"));
        assert!(SQL_LIST_FUNCTIONS.contains("$1"));
        assert!(SQL_LIST_COLUMNS.contains("pg_catalog.pg_attribute"));
        assert!(SQL_LIST_COLUMNS.contains("$1") && SQL_LIST_COLUMNS.contains("$2"));
        assert!(SQL_LIST_INDEXES.contains("pg_catalog.pg_index"));
        assert!(SQL_LIST_CONSTRAINTS.contains("pg_catalog.pg_constraint"));
        assert!(SQL_ERD_SCHEMA_COLUMNS.contains("pg_catalog.pg_class"));
        assert!(SQL_ERD_SCHEMA_COLUMNS.contains("$1"));
        assert!(SQL_ERD_SCHEMA_FOREIGN_KEYS.contains("pg_catalog.pg_constraint"));
        assert!(SQL_ERD_SCHEMA_FOREIGN_KEYS.contains("$1"));
    }
}
