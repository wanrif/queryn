//! MySQL / MariaDB wire value decoding to [`queryn_core::CellValue`].
//!
//! Handles exact `DECIMAL` without precision loss, `BIT`, `JSON`, `ENUM`, `SET`, `YEAR`,
//! zero/invalid dates (`0000-00-00`), and unknown types (falling back to text, never `NULL`).

use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::{Column, Row, Value};
use queryn_core::CellValue;

/// Human-readable MySQL column type label for result grid headers.
pub fn column_type_name(col: &Column) -> String {
    match col.column_type() {
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => "decimal".into(),
        ColumnType::MYSQL_TYPE_TINY => "tinyint".into(),
        ColumnType::MYSQL_TYPE_SHORT => "smallint".into(),
        ColumnType::MYSQL_TYPE_LONG => "int".into(),
        ColumnType::MYSQL_TYPE_LONGLONG => "bigint".into(),
        ColumnType::MYSQL_TYPE_INT24 => "mediumint".into(),
        ColumnType::MYSQL_TYPE_FLOAT => "float".into(),
        ColumnType::MYSQL_TYPE_DOUBLE => "double".into(),
        ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_TIMESTAMP2 => "timestamp".into(),
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE => "date".into(),
        ColumnType::MYSQL_TYPE_TIME | ColumnType::MYSQL_TYPE_TIME2 => "time".into(),
        ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_DATETIME2 => "datetime".into(),
        ColumnType::MYSQL_TYPE_YEAR => "year".into(),
        ColumnType::MYSQL_TYPE_VARCHAR | ColumnType::MYSQL_TYPE_VAR_STRING => {
            if col.flags().contains(ColumnFlags::BINARY_FLAG) && col.character_set() == 63 {
                "varbinary".into()
            } else {
                "varchar".into()
            }
        }
        ColumnType::MYSQL_TYPE_STRING => {
            if col.flags().contains(ColumnFlags::ENUM_FLAG) {
                "enum".into()
            } else if col.flags().contains(ColumnFlags::SET_FLAG) {
                "set".into()
            } else if col.flags().contains(ColumnFlags::BINARY_FLAG) && col.character_set() == 63 {
                "binary".into()
            } else {
                "char".into()
            }
        }
        ColumnType::MYSQL_TYPE_BIT => "bit".into(),
        ColumnType::MYSQL_TYPE_JSON => "json".into(),
        ColumnType::MYSQL_TYPE_ENUM => "enum".into(),
        ColumnType::MYSQL_TYPE_SET => "set".into(),
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB => {
            if col.character_set() == 63 {
                "blob".into()
            } else {
                "text".into()
            }
        }
        ColumnType::MYSQL_TYPE_GEOMETRY => "geometry".into(),
        ColumnType::MYSQL_TYPE_NULL => "null".into(),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

/// Decode a single MySQL [`Value`] with its column metadata into [`CellValue`].
///
/// Only genuine `Value::NULL` becomes `CellValue::Null`.
pub fn decode_value(val: &Value, col_type: ColumnType, flags: ColumnFlags, charset: u16) -> CellValue {
    match val {
        Value::NULL => CellValue::Null,
        Value::Int(i) => CellValue::Int(*i),
        Value::UInt(u) => {
            if let Ok(i) = i64::try_from(*u) {
                CellValue::Int(i)
            } else {
                CellValue::Numeric(u.to_string())
            }
        }
        Value::Float(f) => CellValue::Float(f64::from(*f)),
        Value::Double(d) => CellValue::Float(*d),
        Value::Date(year, month, day, hour, minute, second, micros) => {
            let is_date_only = matches!(
                col_type,
                ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE
            );
            if is_date_only {
                CellValue::Text(format!("{year:04}-{month:02}-{day:02}"))
            } else if *micros > 0 {
                CellValue::Text(format!(
                    "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{micros:06}"
                ))
            } else {
                CellValue::Text(format!(
                    "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
                ))
            }
        }
        Value::Time(is_neg, days, hours, minutes, seconds, micros) => {
            let total_hours = (*days as u64) * 24 + (*hours as u64);
            let sign = if *is_neg { "-" } else { "" };
            if *micros > 0 {
                CellValue::Text(format!(
                    "{sign}{total_hours:02}:{minutes:02}:{seconds:02}.{micros:06}"
                ))
            } else {
                CellValue::Text(format!("{sign}{total_hours:02}:{minutes:02}:{seconds:02}"))
            }
        }
        Value::Bytes(bytes) => decode_bytes(bytes, col_type, flags, charset),
    }
}

fn decode_bytes(bytes: &[u8], col_type: ColumnType, flags: ColumnFlags, charset: u16) -> CellValue {
    match col_type {
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => {
            CellValue::Numeric(String::from_utf8_lossy(bytes).into_owned())
        }
        ColumnType::MYSQL_TYPE_JSON => {
            CellValue::Json(String::from_utf8_lossy(bytes).into_owned())
        }
        ColumnType::MYSQL_TYPE_BIT => {
            let mut bits = String::with_capacity(bytes.len() * 8 + 3);
            bits.push_str("b'");
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut bits, "{b:08b}");
            }
            bits.push('\'');
            CellValue::Text(bits)
        }
        ColumnType::MYSQL_TYPE_YEAR
        | ColumnType::MYSQL_TYPE_TINY
        | ColumnType::MYSQL_TYPE_SHORT
        | ColumnType::MYSQL_TYPE_LONG
        | ColumnType::MYSQL_TYPE_INT24
        | ColumnType::MYSQL_TYPE_LONGLONG => {
            let text = String::from_utf8_lossy(bytes);
            if let Ok(i) = text.trim().parse::<i64>() {
                CellValue::Int(i)
            } else {
                CellValue::Numeric(text.into_owned())
            }
        }
        ColumnType::MYSQL_TYPE_FLOAT | ColumnType::MYSQL_TYPE_DOUBLE => {
            let text = String::from_utf8_lossy(bytes);
            if let Ok(f) = text.trim().parse::<f64>() {
                CellValue::Float(f)
            } else {
                CellValue::Text(text.into_owned())
            }
        }
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB
        | ColumnType::MYSQL_TYPE_GEOMETRY => {
            // charset 63 is MySQL's `binary` collation (real BLOB / VARBINARY / GEOMETRY).
            if charset == 63 {
                CellValue::Bytes(bytes.to_vec())
            } else {
                CellValue::Text(String::from_utf8_lossy(bytes).into_owned())
            }
        }
        _ => {
            let is_binary_col = flags.contains(ColumnFlags::BINARY_FLAG) && charset == 63;
            if is_binary_col {
                CellValue::Bytes(bytes.to_vec())
            } else if let Ok(s) = std::str::from_utf8(bytes) {
                CellValue::Text(s.to_string())
            } else {
                CellValue::Text(format!("<{:?} ({} bytes)>", col_type, bytes.len()))
            }
        }
    }
}

/// Convert a [`mysql_async::Row`] into a row of [`CellValue`]s.
pub fn row_to_cells(row: &Row) -> Vec<CellValue> {
    let cols = row.columns_ref();
    let mut cells = Vec::with_capacity(cols.len());
    for (i, col) in cols.iter().enumerate() {
        let cell = match row.as_ref(i) {
            Some(val) => decode_value(val, col.column_type(), col.flags(), col.character_set()),
            None => CellValue::Null,
        };
        cells.push(cell);
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_decimal_bit_json_year_and_zero_dates_without_loss() {
        // Arbitrary-precision DECIMAL
        let dec = decode_value(
            &Value::Bytes(b"123456789012345678901234567890.1234567890".to_vec()),
            ColumnType::MYSQL_TYPE_NEWDECIMAL,
            ColumnFlags::empty(),
            63,
        );
        assert_eq!(
            dec,
            CellValue::Numeric("123456789012345678901234567890.1234567890".into())
        );

        // BIT
        let bit = decode_value(
            &Value::Bytes(vec![0b0000_0101]),
            ColumnType::MYSQL_TYPE_BIT,
            ColumnFlags::empty(),
            63,
        );
        assert_eq!(bit, CellValue::Text("b'00000101'".into()));

        // JSON
        let json = decode_value(
            &Value::Bytes(b"{\"ok\":true}".to_vec()),
            ColumnType::MYSQL_TYPE_JSON,
            ColumnFlags::empty(),
            45,
        );
        assert_eq!(json, CellValue::Json("{\"ok\":true}".into()));

        // YEAR
        let yr = decode_value(
            &Value::Bytes(b"2026".to_vec()),
            ColumnType::MYSQL_TYPE_YEAR,
            ColumnFlags::empty(),
            63,
        );
        assert_eq!(yr, CellValue::Int(2026));

        // Zero DATE (0000-00-00) & zero DATETIME (0000-00-00 00:00:00)
        let zero_date = decode_value(
            &Value::Date(0, 0, 0, 0, 0, 0, 0),
            ColumnType::MYSQL_TYPE_DATE,
            ColumnFlags::empty(),
            63,
        );
        assert_eq!(zero_date, CellValue::Text("0000-00-00".into()));

        let zero_dt = decode_value(
            &Value::Date(0, 0, 0, 0, 0, 0, 0),
            ColumnType::MYSQL_TYPE_DATETIME,
            ColumnFlags::empty(),
            63,
        );
        assert_eq!(zero_dt, CellValue::Text("0000-00-00 00:00:00".into()));

        // Non-UTF8 unknown type falls back to text, never NULL
        let unknown = decode_value(
            &Value::Bytes(vec![0xff, 0xfe]),
            ColumnType::MYSQL_TYPE_VARCHAR,
            ColumnFlags::empty(),
            45,
        );
        assert!(!unknown.is_null());
    }
}
