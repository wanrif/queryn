use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// A PostgreSQL schema (namespace).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaInfo {
    pub name: String,
}

/// Categories of database objects shown in the schema browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectKind {
    Table,
    View,
    MaterializedView,
    Function,
}

impl ObjectKind {
    pub const ALL: [ObjectKind; 4] = [
        ObjectKind::Table,
        ObjectKind::View,
        ObjectKind::MaterializedView,
        ObjectKind::Function,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            ObjectKind::Table => "Tables",
            ObjectKind::View => "Views",
            ObjectKind::MaterializedView => "Materialized Views",
            ObjectKind::Function => "Functions",
        }
    }

    pub fn key(&self) -> &'static str {
        match self {
            ObjectKind::Table => "tables",
            ObjectKind::View => "views",
            ObjectKind::MaterializedView => "mviews",
            ObjectKind::Function => "functions",
        }
    }
}

impl fmt::Display for ObjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Metadata for a table, view, materialized view, or function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbObjectInfo {
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
    pub estimated_rows: Option<i64>,
    pub signature: Option<String>,
}

/// Column metadata from `pg_catalog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub data_type: String,
    pub is_nullable: bool,
    pub is_primary_key: bool,
    pub is_foreign_key: bool,
    pub foreign_target: Option<String>,
    pub default_value: Option<String>,
}

impl ColumnMeta {
    /// Human-readable badge summary for the schema tree.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.data_type.clone()];
        if self.is_primary_key {
            parts.push("PK".into());
        }
        if self.is_foreign_key {
            if let Some(target) = &self.foreign_target {
                parts.push(format!("FK→{target}"));
            } else {
                parts.push("FK".into());
            }
        }
        if !self.is_nullable {
            parts.push("NOT NULL".into());
        }
        if let Some(default) = &self.default_value {
            parts.push(format!("= {default}"));
        }
        parts.join(" · ")
    }
}

/// Index metadata for a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexMeta {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub predicate: Option<String>,
    #[serde(default)]
    pub definition: String,
}

/// Constraint metadata for a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintMeta {
    pub name: String,
    pub kind: String,
    pub definition: String,
}

/// A directed foreign-key relationship edge between two tables for ERD visualization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyEdge {
    pub constraint_name: String,
    pub from_schema: String,
    pub from_table: String,
    pub from_column: String,
    pub to_schema: String,
    pub to_table: String,
    pub to_column: String,
}

/// A table entity node with its columns for ERD visualization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErdTableNode {
    pub schema: String,
    pub name: String,
    pub columns: Vec<ColumnMeta>,
}

/// Complete ERD graph for a table neighborhood or an entire schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErdGraph {
    pub schema: String,
    pub focus_table: Option<String>,
    pub tables: Vec<ErdTableNode>,
    pub edges: Vec<ForeignKeyEdge>,
}

/// Per-connection lazily populated schema cache.
#[derive(Debug, Default, Clone)]
pub struct SchemaCache {
    pub databases: Option<Vec<String>>,
    pub schemas: Option<Vec<SchemaInfo>>,
    pub objects: HashMap<(String, ObjectKind), Vec<DbObjectInfo>>,
    pub columns: HashMap<(String, String), Vec<ColumnMeta>>,
    pub indexes: HashMap<(String, String), Vec<IndexMeta>>,
    pub constraints: HashMap<(String, String), Vec<ConstraintMeta>>,
}

impl SchemaCache {
    pub fn clear(&mut self) {
        self.databases = None;
        self.schemas = None;
        self.objects.clear();
        self.columns.clear();
        self.indexes.clear();
        self.constraints.clear();
    }

    /// Return all cached table/view names as `(schema, name)` pairs for autocomplete.
    pub fn all_cached_relations(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for ((schema, kind), objs) in &self.objects {
            if matches!(
                kind,
                ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
            ) {
                for obj in objs {
                    out.push((schema.clone(), obj.name.clone()));
                }
            }
        }
        out.sort();
        out
    }

    /// Look up cached columns for a table name (matching any schema if schema is None).
    pub fn columns_for_table(&self, schema: Option<&str>, table: &str) -> Vec<&ColumnMeta> {
        if let Some(s) = schema {
            return self
                .columns
                .get(&(s.to_string(), table.to_string()))
                .map(|cols| cols.iter().collect())
                .unwrap_or_default();
        }
        for ((_, tbl), cols) in &self.columns {
            if tbl.eq_ignore_ascii_case(table) {
                return cols.iter().collect();
            }
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_summary_formats_badges() {
        let col = ColumnMeta {
            name: "user_id".into(),
            data_type: "bigint".into(),
            is_nullable: false,
            is_primary_key: true,
            is_foreign_key: true,
            foreign_target: Some("users.id".into()),
            default_value: Some("nextval('seq')".into()),
        };
        assert_eq!(
            col.summary(),
            "bigint · PK · FK→users.id · NOT NULL · = nextval('seq')"
        );
    }

    #[test]
    fn schema_cache_lookup_and_clear() {
        let mut cache = SchemaCache::default();
        cache.objects.insert(
            ("public".into(), ObjectKind::Table),
            vec![DbObjectInfo {
                schema: "public".into(),
                name: "orders".into(),
                kind: ObjectKind::Table,
                estimated_rows: Some(100),
                signature: None,
            }],
        );
        cache.columns.insert(
            ("public".into(), "orders".into()),
            vec![ColumnMeta {
                name: "id".into(),
                data_type: "integer".into(),
                is_nullable: false,
                is_primary_key: true,
                is_foreign_key: false,
                foreign_target: None,
                default_value: None,
            }],
        );
        assert_eq!(
            cache.all_cached_relations(),
            vec![("public".into(), "orders".into())]
        );
        assert_eq!(cache.columns_for_table(None, "orders").len(), 1);
        cache.clear();
        assert!(cache.all_cached_relations().is_empty());
    }
}
