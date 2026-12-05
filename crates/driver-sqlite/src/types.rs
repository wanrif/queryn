//! SQLite storage-class value decoding and parameter conversion.
//!
//! SQLite uses dynamic typing (NULL, INTEGER, REAL, TEXT, BLOB). Decoding strictly by
//! `rusqlite::types::ValueRef` guarantees we never crash on mixed-type columns or unusual
//! declared types, and never silently coerce errors to `NULL`.

use queryn_core::CellValue;
use rusqlite::types::{Value, ValueRef};

/// Decode a SQLite [`ValueRef`] by its actual storage class.
pub fn value_ref_to_cell(v: ValueRef<'_>) -> CellValue {
    match v {
        ValueRef::Null => CellValue::Null,
        ValueRef::Integer(i) => CellValue::Int(i),
        ValueRef::Real(f) => CellValue::Float(f),
        ValueRef::Text(bytes) => CellValue::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => CellValue::Bytes(bytes.to_vec()),
    }
}

/// Convert a text-encoded staged mutation parameter into a SQLite [`Value`].
///
/// Decodes `\x...` hex strings back into `Value::Blob` when `declared_type` is `BLOB` (or when
/// the value starts with `\x` and decodes cleanly for a blob column), and parses integer/real
/// values when appropriate while preserving exact text otherwise.
pub fn typed_param_to_sqlite_value(value: Option<&str>, declared_type: &str) -> Value {
    let Some(raw) = value else {
        return Value::Null;
    };
    let upper = declared_type.trim().to_ascii_uppercase();
    if upper.contains("BLOB")
        && let Some(hex) = raw.strip_prefix("\\x")
        && let Some(bytes) = decode_hex(hex)
    {
        return Value::Blob(bytes);
    }
    if upper.contains("INT")
        && let Ok(i) = raw.trim().parse::<i64>()
    {
        return Value::Integer(i);
    }
    if (upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB"))
        && let Ok(f) = raw.trim().parse::<f64>()
    {
        return Value::Real(f);
    }
    Value::Text(raw.to_string())
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_sqlite_storage_classes() {
        assert_eq!(value_ref_to_cell(ValueRef::Null), CellValue::Null);
        assert_eq!(
            value_ref_to_cell(ValueRef::Integer(-42)),
            CellValue::Int(-42)
        );
        assert_eq!(
            value_ref_to_cell(ValueRef::Real(3.25)),
            CellValue::Float(3.25)
        );
        assert_eq!(
            value_ref_to_cell(ValueRef::Text(b"hello")),
            CellValue::Text("hello".into())
        );
        assert_eq!(
            value_ref_to_cell(ValueRef::Blob(&[0xde, 0xad])),
            CellValue::Bytes(vec![0xde, 0xad])
        );
    }

    #[test]
    fn converts_blob_hex_and_integers_for_staged_edits() {
        assert_eq!(
            typed_param_to_sqlite_value(Some("\\xdeadbeef"), "BLOB"),
            Value::Blob(vec![0xde, 0xad, 0xbe, 0xef])
        );
        assert_eq!(
            typed_param_to_sqlite_value(Some("123"), "INTEGER"),
            Value::Integer(123)
        );
        assert_eq!(typed_param_to_sqlite_value(None, "TEXT"), Value::Null);
    }
}
