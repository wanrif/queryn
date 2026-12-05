use std::collections::HashMap;

use crate::SchemaCache;

/// Kind of SQL autocomplete suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionKind {
    Keyword,
    Schema,
    Table,
    Column,
}

/// A single SQL autocomplete suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlSuggestion {
    pub label: String,
    pub detail: Option<String>,
    pub kind: SuggestionKind,
}

const PG_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS NULL",
    "IS NOT NULL",
    "JOIN",
    "INNER JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "FULL OUTER JOIN",
    "CROSS JOIN",
    "ON",
    "USING",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "DISTINCT",
    "AS",
    "ASC",
    "DESC",
    "NULLS FIRST",
    "NULLS LAST",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "RETURNING",
    "WITH",
    "RECURSIVE",
    "UNION",
    "UNION ALL",
    "INTERSECT",
    "EXCEPT",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "CAST",
    "COALESCE",
    "NULLIF",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "CREATE TABLE",
    "ALTER TABLE",
    "DROP TABLE",
    "CREATE INDEX",
    "EXPLAIN ANALYZE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "ILIKE",
    "LIKE",
    "BETWEEN",
    "EXISTS",
    "TRUE",
    "FALSE",
];

/// Compute context-aware SQL completions at `cursor_byte` using the per-connection [`SchemaCache`].
///
/// - Stage 1: PostgreSQL keywords + cached tables and columns.
/// - Stage 2: After `FROM`/`JOIN`, prioritizes tables/views; after `alias.` or `table.`,
///   suggests columns of that table (or tables of that schema).
pub fn suggest_completions(
    sql: &str,
    cursor_byte: usize,
    cache: Option<&SchemaCache>,
) -> Vec<SqlSuggestion> {
    let safe_cursor = cursor_byte.min(sql.len());
    let before = &sql[..safe_cursor];

    // Extract current word prefix and optional qualifier before '.' (e.g. `u.em` -> qualifier=`u`, prefix=`em`).
    let (qualifier, prefix) = extract_qualifier_and_prefix(before);
    let prefix_lower = prefix.to_ascii_lowercase();

    // Stage 2a: Qualified completion (`alias.` or `table.` or `schema.`).
    if let Some(qual) = qualifier {
        let Some(cache) = cache else {
            return Vec::new();
        };
        let aliases = extract_table_aliases(sql);
        let qual_lower = qual.to_ascii_lowercase();

        let mut out = Vec::new();

        // Check if qualifier is a table alias or direct table name.
        let resolved = aliases.get(&qual_lower).cloned();
        let (schema_opt, table_name) = match resolved {
            Some((s, t)) => (s, t),
            None => (None, qual.to_string()),
        };

        for col in cache.columns_for_table(schema_opt.as_deref(), &table_name) {
            if prefix_lower.is_empty() || col.name.to_ascii_lowercase().starts_with(&prefix_lower) {
                out.push(SqlSuggestion {
                    label: col.name.clone(),
                    detail: Some(col.summary()),
                    kind: SuggestionKind::Column,
                });
            }
        }

        // Also check if qualifier is a schema name (`public.`).
        for (schema, rel_name) in cache.all_cached_relations() {
            if schema.eq_ignore_ascii_case(qual)
                && (prefix_lower.is_empty()
                    || rel_name.to_ascii_lowercase().starts_with(&prefix_lower))
            {
                out.push(SqlSuggestion {
                    label: rel_name,
                    detail: Some(format!("table in {schema}")),
                    kind: SuggestionKind::Table,
                });
            }
        }

        return out;
    }

    // Stage 2b: After FROM or JOIN -> suggest schemas and tables first.
    let prev_kw = previous_keyword(before, prefix.len());
    let expect_table = matches!(
        prev_kw.as_deref(),
        Some("FROM" | "JOIN" | "INTO" | "UPDATE" | "TABLE")
    );

    let mut results = Vec::new();

    if let Some(cache) = cache {
        if expect_table {
            if let Some(schemas) = &cache.schemas {
                for s in schemas {
                    if prefix_lower.is_empty()
                        || s.name.to_ascii_lowercase().starts_with(&prefix_lower)
                    {
                        results.push(SqlSuggestion {
                            label: s.name.clone(),
                            detail: Some("schema".into()),
                            kind: SuggestionKind::Schema,
                        });
                    }
                }
            }
            for (schema, rel) in cache.all_cached_relations() {
                if prefix_lower.is_empty() || rel.to_ascii_lowercase().starts_with(&prefix_lower) {
                    results.push(SqlSuggestion {
                        label: rel,
                        detail: Some(schema),
                        kind: SuggestionKind::Table,
                    });
                }
            }
            if !results.is_empty() {
                return results;
            }
        }

        // Stage 1: Suggest cached tables and columns matching prefix.
        for (schema, rel) in cache.all_cached_relations() {
            if !prefix_lower.is_empty() && rel.to_ascii_lowercase().starts_with(&prefix_lower) {
                results.push(SqlSuggestion {
                    label: rel,
                    detail: Some(schema),
                    kind: SuggestionKind::Table,
                });
            }
        }

        // Suggest columns of tables referenced in this query.
        let aliases = extract_table_aliases(sql);
        for (schema_opt, tbl) in aliases.values() {
            for col in cache.columns_for_table(schema_opt.as_deref(), tbl) {
                if prefix_lower.is_empty()
                    || col.name.to_ascii_lowercase().starts_with(&prefix_lower)
                {
                    results.push(SqlSuggestion {
                        label: col.name.clone(),
                        detail: Some(format!("{tbl}.{} ({})", col.name, col.data_type)),
                        kind: SuggestionKind::Column,
                    });
                }
            }
        }
    }

    // Stage 1: PostgreSQL keywords.
    for &kw in PG_KEYWORDS {
        if prefix_lower.is_empty() || kw.to_ascii_lowercase().starts_with(&prefix_lower) {
            results.push(SqlSuggestion {
                label: kw.to_string(),
                detail: Some("keyword".into()),
                kind: SuggestionKind::Keyword,
            });
        }
    }

    // Deduplicate by (lowercase label, kind) to avoid duplicate entries.
    let mut seen = std::collections::HashSet::new();
    results.retain(|s| seen.insert((s.label.to_ascii_lowercase(), s.kind as u8)));

    results
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn extract_qualifier_and_prefix(before: &str) -> (Option<&str>, &str) {
    let prefix_start = before
        .rfind(|c: char| !is_ident_char(c))
        .map(|i| i + 1)
        .unwrap_or(0);
    let prefix = &before[prefix_start..];
    let head = &before[..prefix_start];

    if let Some(without_dot) = head.strip_suffix('.') {
        let qual_start = without_dot
            .rfind(|c: char| !is_ident_char(c))
            .map(|i| i + 1)
            .unwrap_or(0);
        let qual = &without_dot[qual_start..];
        if !qual.is_empty() {
            return (Some(qual), prefix);
        }
    }

    (None, prefix)
}

fn previous_keyword(before: &str, prefix_len: usize) -> Option<String> {
    let head = before[..before.len().saturating_sub(prefix_len)].trim_end();
    let word = head
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()?;
    if word.is_empty() {
        None
    } else {
        Some(word.to_ascii_uppercase())
    }
}

/// Extract `alias -> (Option<schema>, table_name)` mappings from `FROM` and `JOIN` clauses.
fn extract_table_aliases(sql: &str) -> HashMap<String, (Option<String>, String)> {
    let mut map = HashMap::new();
    let tokens: Vec<&str> = sql
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')'))
        .filter(|t| !t.is_empty())
        .collect();

    let mut i = 0;
    while i < tokens.len() {
        let upper = tokens[i].to_ascii_uppercase();
        if matches!(upper.as_str(), "FROM" | "JOIN")
            && let Some(&raw_table) = tokens.get(i + 1)
        {
            let cleaned = raw_table.trim_matches('"');
            let (schema_opt, table_name) = match cleaned.split_once('.') {
                Some((s, t)) => (
                    Some(s.trim_matches('"').to_string()),
                    t.trim_matches('"').to_string(),
                ),
                None => (None, cleaned.to_string()),
            };
            map.insert(
                table_name.to_ascii_lowercase(),
                (schema_opt.clone(), table_name.clone()),
            );

            // Optional `AS alias` or bare `alias`.
            let alias_candidate = match tokens.get(i + 2).map(|t| t.to_ascii_uppercase()) {
                Some(ref s) if s == "AS" => tokens.get(i + 3).copied(),
                Some(_) => tokens.get(i + 2).copied(),
                None => None,
            };
            if let Some(alias) = alias_candidate {
                let alias_upper = alias.to_ascii_uppercase();
                let is_clause_kw = matches!(
                    alias_upper.as_str(),
                    "WHERE"
                        | "JOIN"
                        | "INNER"
                        | "LEFT"
                        | "RIGHT"
                        | "FULL"
                        | "CROSS"
                        | "ON"
                        | "GROUP"
                        | "ORDER"
                        | "LIMIT"
                        | "OFFSET"
                        | "HAVING"
                        | "UNION"
                        | "SET"
                );
                if !is_clause_kw && alias.chars().all(is_ident_char) {
                    map.insert(alias.to_ascii_lowercase(), (schema_opt, table_name));
                }
            }
        }
        i += 1;
    }

    map
}

/// A table/view reference resolved under a hover byte offset in a SQL editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoveredRelation {
    pub schema: Option<String>,
    pub table: String,
    pub byte_range: std::ops::Range<usize>,
}

/// Resolve the table/view identifier (or alias) at byte `offset` in `sql`.
///
/// Supports bare table names (`posts`), schema-qualified names (`public.posts`), quoted
/// identifiers (`"posts"`, `` `posts` ``), and table aliases (`p` in `FROM posts p WHERE p.id`).
pub fn resolve_hovered_relation(sql: &str, offset: usize) -> Option<HoveredRelation> {
    if sql.is_empty() || offset > sql.len() {
        return None;
    }
    let bytes = sql.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';

    // Locate identifier byte range containing `offset` (or immediately preceding it).
    let pos = if offset < bytes.len() && is_ident(bytes[offset]) {
        offset
    } else if offset > 0 && is_ident(bytes[offset - 1]) {
        offset - 1
    } else {
        return None;
    };

    let mut start = pos;
    while start > 0 && is_ident(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = pos + 1;
    while end < bytes.len() && is_ident(bytes[end]) {
        end += 1;
    }

    let word = &sql[start..end];
    if word.is_empty() {
        return None;
    }

    // Check for preceding `schema.` (with optional quotes around schema or word).
    let mut before_start = start;
    if before_start > 0 && matches!(bytes[before_start - 1], b'"' | b'`') {
        before_start -= 1;
    }
    let explicit_schema = if before_start > 0 && bytes[before_start - 1] == b'.' {
        let mut s_end = before_start - 1;
        if s_end > 0 && matches!(bytes[s_end - 1], b'"' | b'`') {
            s_end -= 1;
        }
        let mut s_start = s_end;
        while s_start > 0 && is_ident(bytes[s_start - 1]) {
            s_start -= 1;
        }
        let candidate = &sql[s_start..s_end];
        if !candidate.is_empty() {
            Some(candidate.to_string())
        } else {
            None
        }
    } else {
        None
    };

    // If preceded by `<alias>.`, this word is likely a column name, not a table name,
    // unless `<alias>` is actually a schema name (handled by the caller via SchemaCache).
    let aliases = extract_table_aliases(sql);
    let lower = word.to_ascii_lowercase();

    if explicit_schema.is_none()
        && let Some((alias_schema, alias_table)) = aliases.get(&lower)
    {
        return Some(HoveredRelation {
            schema: alias_schema.clone(),
            table: alias_table.clone(),
            byte_range: start..end,
        });
    }

    // Skip bare SQL keywords (e.g. SELECT, FROM, WHERE) unless schema-qualified.
    if explicit_schema.is_none() && PG_KEYWORDS.iter().any(|kw| kw.eq_ignore_ascii_case(word)) {
        return None;
    }

    Some(HoveredRelation {
        schema: explicit_schema,
        table: word.to_string(),
        byte_range: start..end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColumnMeta, DbObjectInfo, ObjectKind};

    fn sample_cache() -> SchemaCache {
        let mut cache = SchemaCache::default();
        cache.objects.insert(
            ("public".into(), ObjectKind::Table),
            vec![
                DbObjectInfo {
                    schema: "public".into(),
                    name: "users".into(),
                    kind: ObjectKind::Table,
                    estimated_rows: None,
                    signature: None,
                },
                DbObjectInfo {
                    schema: "public".into(),
                    name: "orders".into(),
                    kind: ObjectKind::Table,
                    estimated_rows: None,
                    signature: None,
                },
            ],
        );
        cache.columns.insert(
            ("public".into(), "users".into()),
            vec![
                ColumnMeta {
                    name: "id".into(),
                    data_type: "bigint".into(),
                    is_nullable: false,
                    is_primary_key: true,
                    is_foreign_key: false,
                    foreign_target: None,
                    default_value: None,
                },
                ColumnMeta {
                    name: "email".into(),
                    data_type: "text".into(),
                    is_nullable: false,
                    is_primary_key: false,
                    is_foreign_key: false,
                    foreign_target: None,
                    default_value: None,
                },
            ],
        );
        cache
    }

    #[test]
    fn suggests_tables_after_from() {
        let cache = sample_cache();
        let sql = "SELECT * FROM u";
        let items = suggest_completions(sql, sql.len(), Some(&cache));
        assert!(
            items
                .iter()
                .any(|s| s.label == "users" && s.kind == SuggestionKind::Table)
        );
    }

    #[test]
    fn suggests_alias_columns_after_dot() {
        let cache = sample_cache();
        let sql = "SELECT u.e FROM public.users AS u";
        let cursor = sql.find("u.e").unwrap() + 3;
        let items = suggest_completions(sql, cursor, Some(&cache));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "email");
        assert_eq!(items[0].kind, SuggestionKind::Column);
    }

    #[test]
    fn suggests_keywords_without_schema() {
        let sql = "SEL";
        let items = suggest_completions(sql, sql.len(), None);
        assert!(
            items
                .iter()
                .any(|s| s.label == "SELECT" && s.kind == SuggestionKind::Keyword)
        );
    }

    #[test]
    fn resolves_hovered_table_qualified_and_alias() {
        let sql = "SELECT * FROM public.posts p WHERE p.score > 0";

        let bare_offset = sql.find("posts").unwrap() + 2;
        let rel = resolve_hovered_relation(sql, bare_offset).expect("should resolve posts");
        assert_eq!(rel.schema.as_deref(), Some("public"));
        assert_eq!(rel.table, "posts");
        assert_eq!(&sql[rel.byte_range], "posts");

        let alias_offset = sql.find("p.score").unwrap();
        let alias_rel = resolve_hovered_relation(sql, alias_offset).expect("should resolve alias");
        assert_eq!(alias_rel.schema.as_deref(), Some("public"));
        assert_eq!(alias_rel.table, "posts");
        assert_eq!(&sql[alias_rel.byte_range], "p");

        assert!(resolve_hovered_relation(sql, 2).is_none());
    }
}
