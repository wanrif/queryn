//! Driver-neutral CSV and JSON export helpers for in-memory result sets.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::{CellValue, ColumnInfo, QuerynError, Result};

/// Export already-loaded rows to a CSV file (RFC 4180).
pub fn export_rows_to_csv(
    columns: &[ColumnInfo],
    rows: &[Vec<CellValue>],
    path: &Path,
) -> Result<usize> {
    let file = File::create(path)
        .map_err(|e| QuerynError::Storage(format!("failed to create CSV file: {e}")))?;
    let mut writer = csv::Writer::from_writer(BufWriter::new(file));

    writer
        .write_record(columns.iter().map(|c| c.name.as_str()))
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

/// Export already-loaded rows to a pretty JSON array file.
pub fn export_rows_to_json(
    columns: &[ColumnInfo],
    rows: &[Vec<CellValue>],
    path: &Path,
) -> Result<usize> {
    let file = File::create(path)
        .map_err(|e| QuerynError::Storage(format!("failed to create JSON file: {e}")))?;
    let mut writer = BufWriter::new(file);

    writer
        .write_all(b"[\n")
        .map_err(|e| QuerynError::Storage(format!("failed to write JSON: {e}")))?;

    for (idx, row) in rows.iter().enumerate() {
        let mut obj = serde_json::Map::with_capacity(columns.len());
        for (col, cell) in columns.iter().zip(row.iter()) {
            obj.insert(col.name.clone(), cell.to_json_value());
        }
        if idx > 0 {
            writer
                .write_all(b",\n")
                .map_err(|e| QuerynError::Storage(format!("failed to write JSON: {e}")))?;
        }
        serde_json::to_writer(&mut writer, &serde_json::Value::Object(obj))
            .map_err(|e| QuerynError::Storage(format!("failed to serialize JSON row: {e}")))?;
    }

    writer
        .write_all(b"\n]\n")
        .map_err(|e| QuerynError::Storage(format!("failed to write JSON: {e}")))?;
    writer
        .flush()
        .map_err(|e| QuerynError::Storage(format!("failed to flush JSON file: {e}")))?;
    Ok(rows.len())
}
