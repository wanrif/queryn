use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::Path;

use futures_util::TryStreamExt as _;
use futures_util::pin_mut;
use queryn_core::{CellValue, ColumnInfo, QuerynError, Result};

use crate::types::row_to_cells;
use crate::{PgConnection, format_pg_error};

impl PgConnection {
    /// Stream query results directly from PostgreSQL to a CSV file using O(1) memory.
    pub async fn export_query_to_csv(&self, sql: &str, path: &Path) -> Result<usize> {
        let stmt = self
            .client()
            .prepare(sql)
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        let headers: Vec<String> = stmt
            .columns()
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        let file = File::create(path)
            .map_err(|e| QuerynError::Storage(format!("failed to create CSV file: {e}")))?;
        let mut writer = csv::Writer::from_writer(BufWriter::new(file));

        writer
            .write_record(&headers)
            .map_err(|e| QuerynError::Storage(format!("failed to write CSV header: {e}")))?;

        let empty_params: [&(dyn tokio_postgres::types::ToSql + Sync); 0] = [];
        let stream = self
            .client()
            .query_raw(&stmt, empty_params)
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
        pin_mut!(stream);

        let mut count = 0usize;
        while let Some(row) = stream
            .try_next()
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?
        {
            let cells = row_to_cells(&row);
            let record: Vec<String> = cells
                .iter()
                .map(|c| {
                    if c.is_null() {
                        String::new()
                    } else {
                        c.display_text()
                    }
                })
                .collect();
            writer
                .write_record(&record)
                .map_err(|e| QuerynError::Storage(format!("failed to write CSV row: {e}")))?;
            count += 1;
        }

        writer
            .flush()
            .map_err(|e| QuerynError::Storage(format!("failed to flush CSV file: {e}")))?;
        Ok(count)
    }

    /// Stream query results directly from PostgreSQL to a JSON array file using O(1) memory.
    pub async fn export_query_to_json(&self, sql: &str, path: &Path) -> Result<usize> {
        let stmt = self
            .client()
            .prepare(sql)
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;

        let headers: Vec<String> = stmt
            .columns()
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        let file = File::create(path)
            .map_err(|e| QuerynError::Storage(format!("failed to create JSON file: {e}")))?;
        let mut writer = BufWriter::new(file);

        writer
            .write_all(b"[\n")
            .map_err(|e| QuerynError::Storage(format!("failed to write JSON start: {e}")))?;

        let empty_params: [&(dyn tokio_postgres::types::ToSql + Sync); 0] = [];
        let stream = self
            .client()
            .query_raw(&stmt, empty_params)
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?;
        pin_mut!(stream);

        let mut count = 0usize;
        while let Some(row) = stream
            .try_next()
            .await
            .map_err(|e| QuerynError::Query(format_pg_error(&e)))?
        {
            if count > 0 {
                writer
                    .write_all(b",\n")
                    .map_err(|e| QuerynError::Storage(format!("failed to write JSON sep: {e}")))?;
            }
            let cells = row_to_cells(&row);
            write_json_row(&mut writer, &headers, &cells)?;
            count += 1;
        }

        writer
            .write_all(b"\n]\n")
            .map_err(|e| QuerynError::Storage(format!("failed to write JSON end: {e}")))?;
        writer
            .flush()
            .map_err(|e| QuerynError::Storage(format!("failed to flush JSON file: {e}")))?;
        Ok(count)
    }
}

/// Export already-loaded rows to CSV.
pub fn export_rows_to_csv(
    columns: &[ColumnInfo],
    rows: &[Vec<CellValue>],
    path: &Path,
) -> Result<usize> {
    let file = File::create(path)
        .map_err(|e| QuerynError::Storage(format!("failed to create CSV file: {e}")))?;
    let mut writer = csv::Writer::from_writer(BufWriter::new(file));
    let headers: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    writer
        .write_record(&headers)
        .map_err(|e| QuerynError::Storage(format!("failed to write CSV header: {e}")))?;

    for row in rows {
        let record: Vec<String> = row
            .iter()
            .map(|c| {
                if c.is_null() {
                    String::new()
                } else {
                    c.display_text()
                }
            })
            .collect();
        writer
            .write_record(&record)
            .map_err(|e| QuerynError::Storage(format!("failed to write CSV row: {e}")))?;
    }
    writer
        .flush()
        .map_err(|e| QuerynError::Storage(format!("failed to flush CSV file: {e}")))?;
    Ok(rows.len())
}

/// Export already-loaded rows to JSON.
pub fn export_rows_to_json(
    columns: &[ColumnInfo],
    rows: &[Vec<CellValue>],
    path: &Path,
) -> Result<usize> {
    let file = File::create(path)
        .map_err(|e| QuerynError::Storage(format!("failed to create JSON file: {e}")))?;
    let mut writer = BufWriter::new(file);
    let headers: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();

    writer
        .write_all(b"[\n")
        .map_err(|e| QuerynError::Storage(format!("failed to write JSON start: {e}")))?;
    for (idx, row) in rows.iter().enumerate() {
        if idx > 0 {
            writer
                .write_all(b",\n")
                .map_err(|e| QuerynError::Storage(format!("failed to write JSON sep: {e}")))?;
        }
        write_json_row(&mut writer, &headers, row)?;
    }
    writer
        .write_all(b"\n]\n")
        .map_err(|e| QuerynError::Storage(format!("failed to write JSON end: {e}")))?;
    writer
        .flush()
        .map_err(|e| QuerynError::Storage(format!("failed to flush JSON file: {e}")))?;
    Ok(rows.len())
}

fn write_json_row<W: std::io::Write>(
    writer: &mut W,
    headers: &[String],
    cells: &[CellValue],
) -> Result<()> {
    let mut obj = serde_json::Map::with_capacity(headers.len());
    for (col, cell) in headers.iter().zip(cells.iter()) {
        obj.insert(col.clone(), cell.to_json_value());
    }
    serde_json::to_writer(writer, &serde_json::Value::Object(obj))
        .map_err(|e| QuerynError::Storage(format!("failed to serialize JSON row: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_csv_and_json_roundtrip() {
        let dir = std::env::temp_dir();
        let csv_path = dir.join(format!("queryn_test_{}.csv", uuid::Uuid::new_v4()));
        let json_path = dir.join(format!("queryn_test_{}.json", uuid::Uuid::new_v4()));

        let cols = vec![
            ColumnInfo {
                name: "id".into(),
                type_name: "int4".into(),
            },
            ColumnInfo {
                name: "note".into(),
                type_name: "text".into(),
            },
        ];
        let rows = vec![
            vec![CellValue::Int(1), CellValue::Text("hello, world".into())],
            vec![CellValue::Int(2), CellValue::Null],
        ];

        assert_eq!(export_rows_to_csv(&cols, &rows, &csv_path).unwrap(), 2);
        let csv_text = std::fs::read_to_string(&csv_path).unwrap();
        assert!(csv_text.contains("id,note"));
        assert!(csv_text.contains("\"hello, world\""));
        let _ = std::fs::remove_file(&csv_path);

        assert_eq!(export_rows_to_json(&cols, &rows, &json_path).unwrap(), 2);
        let json_text = std::fs::read_to_string(&json_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 2);
        assert_eq!(parsed[1]["note"], serde_json::Value::Null);
        let _ = std::fs::remove_file(&json_path);
    }
}
