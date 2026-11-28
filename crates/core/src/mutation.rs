//! Driver-neutral staged row/cell mutation types for atomic transactional commits.

use crate::CellValue;

/// A typed text parameter bound via a driver-specific placeholder/cast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedParam {
    pub value: Option<String>,
    pub pg_type: String,
}

impl TypedParam {
    pub fn from_cell(cell: &CellValue, col_type: impl Into<String>) -> Self {
        let value = if cell.is_null() {
            None
        } else {
            Some(cell.display_text())
        };
        Self {
            value,
            pg_type: col_type.into(),
        }
    }
}

/// A single staged row/cell mutation to be committed atomically inside a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedMutation {
    Update {
        schema: String,
        table: String,
        /// Column assignments `(column_name, new_value)` for this row.
        assignments: Vec<(String, TypedParam)>,
        /// Primary-key (or `rowid` / all-original-column) predicates identifying the row.
        predicates: Vec<(String, TypedParam)>,
    },
    Insert {
        schema: String,
        table: String,
        /// Empty means `INSERT INTO ... DEFAULT VALUES`.
        columns: Vec<(String, TypedParam)>,
    },
    Delete {
        schema: String,
        table: String,
        predicates: Vec<(String, TypedParam)>,
    },
}
