use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::time::Duration;

/// Default maximum rows streamed per query execution before pausing with "Load More".
pub const DEFAULT_ROW_LIMIT: usize = 1_000;

/// Metadata for a column in a query result set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub type_name: String,
}

/// Typed cell value for the result grid, preserving NULL vs empty string and exact numerics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CellValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Numeric(String),
    Text(String),
    Json(String),
    Bytes(Vec<u8>),
    Array(String),
}

impl CellValue {
    pub fn is_null(&self) -> bool {
        matches!(self, CellValue::Null)
    }

    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            CellValue::Int(_) | CellValue::Float(_) | CellValue::Numeric(_)
        )
    }

    /// Text shown in the result grid cell (and copied to clipboard).
    pub fn display_text(&self) -> String {
        match self {
            CellValue::Null => "NULL".into(),
            CellValue::Bool(b) => b.to_string(),
            CellValue::Int(i) => i.to_string(),
            CellValue::Float(f) => f.to_string(),
            CellValue::Numeric(s) => s.clone(),
            CellValue::Text(s) => s.clone(),
            CellValue::Json(s) => s.clone(),
            CellValue::Bytes(bytes) => {
                let mut out = String::with_capacity(2 + bytes.len() * 2);
                out.push_str("\\x");
                for b in bytes {
                    use std::fmt::Write;
                    let _ = write!(&mut out, "{b:02x}");
                }
                out
            }
            CellValue::Array(s) => s.clone(),
        }
    }

    /// Convert to a `serde_json::Value` for JSON export.
    pub fn to_json_value(&self) -> serde_json::Value {
        match self {
            CellValue::Null => serde_json::Value::Null,
            CellValue::Bool(b) => serde_json::Value::Bool(*b),
            CellValue::Int(i) => serde_json::Value::Number((*i).into()),
            CellValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or_else(|| serde_json::Value::String(f.to_string())),
            CellValue::Numeric(s) => serde_json::Value::String(s.clone()),
            CellValue::Text(s) => serde_json::Value::String(s.clone()),
            CellValue::Json(s) => {
                serde_json::from_str(s).unwrap_or_else(|_| serde_json::Value::String(s.clone()))
            }
            CellValue::Bytes(_) => serde_json::Value::String(self.display_text()),
            CellValue::Array(s) => serde_json::Value::String(s.clone()),
        }
    }

    /// Client-side comparison for sorting loaded rows (NULLs sort last in ascending order).
    pub fn cmp_for_sort(&self, other: &Self) -> Ordering {
        match (self, other) {
            (CellValue::Null, CellValue::Null) => Ordering::Equal,
            (CellValue::Null, _) => Ordering::Greater,
            (_, CellValue::Null) => Ordering::Less,
            (CellValue::Int(a), CellValue::Int(b)) => a.cmp(b),
            (CellValue::Float(a), CellValue::Float(b)) => {
                a.partial_cmp(b).unwrap_or(Ordering::Equal)
            }
            (CellValue::Bool(a), CellValue::Bool(b)) => a.cmp(b),
            (CellValue::Numeric(a), CellValue::Numeric(b)) => {
                match (a.parse::<f64>(), b.parse::<f64>()) {
                    (Ok(fa), Ok(fb)) => fa.partial_cmp(&fb).unwrap_or_else(|| a.cmp(b)),
                    _ => a.cmp(b),
                }
            }
            _ => self.display_text().cmp(&other.display_text()),
        }
    }
}

/// Summary emitted when a query completes.
#[derive(Debug, Clone)]
pub struct QuerySummary {
    pub rows_loaded: usize,
    pub rows_affected: Option<u64>,
    pub has_more: bool,
    pub duration: Duration,
    pub command_tag: Option<String>,
}

/// Incremental streaming events sent from the Tokio database worker to the GPUI UI.
#[derive(Debug, Clone)]
pub enum QueryEvent {
    Columns(Vec<ColumnInfo>),
    Rows(Vec<Vec<CellValue>>),
    Completed(QuerySummary),
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_differs_from_empty_string() {
        assert!(CellValue::Null.is_null());
        assert!(!CellValue::Text(String::new()).is_null());
        assert_eq!(CellValue::Null.display_text(), "NULL");
        assert_eq!(CellValue::Text(String::new()).display_text(), "");
    }

    #[test]
    fn bytea_formats_as_postgres_hex() {
        assert_eq!(
            CellValue::Bytes(vec![0xde, 0xad, 0xbe, 0xef]).display_text(),
            "\\xdeadbeef"
        );
    }

    #[test]
    fn sort_orders_numbers_and_nulls_last() {
        assert_eq!(
            CellValue::Int(2).cmp_for_sort(&CellValue::Int(10)),
            Ordering::Less
        );
        assert_eq!(
            CellValue::Null.cmp_for_sort(&CellValue::Int(1)),
            Ordering::Greater
        );
    }
}
