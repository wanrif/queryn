use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{CellValue, ColumnInfo};

/// Active inline editor mounted directly inside a table cell.
#[derive(Clone)]
pub struct InlineCellEditor {
    pub actual_row: usize,
    pub actual_col: usize,
    pub vis_row: usize,
    pub vis_col: usize,
    pub input: Entity<InputState>,
}

/// Actions triggered from cell editing or right-click context menu.
#[derive(Clone, Debug)]
pub enum GridAction {
    StartInlineEdit {
        vis_row: usize,
        vis_col: usize,
        actual_row: usize,
        col_ix: usize,
    },
    CommitInlineEdit {
        advance: Option<(isize, isize)>,
        open_next: bool,
    },
    CancelInlineEdit,
    EditCellModal {
        actual_row: usize,
        col_ix: usize,
    },
    RevertCell {
        actual_row: usize,
        col_ix: usize,
    },
    ViewJson {
        col_name: String,
        content: String,
    },
    SetCellNull {
        actual_row: usize,
        col_ix: usize,
    },
    PasteCell {
        actual_row: usize,
        col_ix: usize,
    },
    QuickFilter {
        where_clause: String,
    },
    AddRow,
    CloneRow {
        actual_row: usize,
    },
    DeleteRow {
        actual_row: usize,
    },
}

pub type GridActionHandler = Rc<dyn Fn(GridAction, &mut Window, &mut App)>;

/// Virtualized `gpui-component` TableDelegate backing the Queryn result grid.
pub struct ResultTableDelegate {
    columns: Vec<ColumnInfo>,
    table_columns: Vec<Column>,
    /// Actual column indices hidden via the Columns visibility menu.
    hidden_columns: HashSet<usize>,
    /// Ordered actual column indices currently shown in the table.
    visible_columns: Vec<usize>,
    /// Spreadsheet-style rectangular cell selection in visible `(row_ix, vis_col_ix)` coordinates.
    selection_anchor: Option<(usize, usize)>,
    selection_end: Option<(usize, usize)>,
    is_selecting_drag: bool,
    rows: Vec<Vec<CellValue>>,
    /// Maps visible row index -> index into `rows` (supports client-side sorting without cloning rows).
    row_order: Vec<usize>,
    active_sort: Option<(usize, ColumnSort)>,
    /// Optional `(schema, table)` target when opened from Table Viewer.
    target_table: Option<(String, String)>,
    /// Staged dirty cell markers `(actual_row, col_ix)`.
    dirty_cells: HashSet<(usize, usize)>,
    /// Newly staged insert row indices (actual row index).
    staged_inserts: HashSet<usize>,
    /// Existing row indices staged for deletion (actual row index).
    staged_deletes: HashSet<usize>,
    /// Active inline cell editor, if the user is currently typing directly inside a cell.
    inline_editor: Option<InlineCellEditor>,
    on_action: Option<GridActionHandler>,
}

impl Default for ResultTableDelegate {
    fn default() -> Self {
        Self::new()
    }
}

impl ResultTableDelegate {
    pub fn new() -> Self {
        Self {
            columns: Vec::new(),
            table_columns: Vec::new(),
            hidden_columns: HashSet::new(),
            visible_columns: Vec::new(),
            selection_anchor: None,
            selection_end: None,
            is_selecting_drag: false,
            rows: Vec::new(),
            row_order: Vec::new(),
            active_sort: None,
            target_table: None,
            dirty_cells: HashSet::new(),
            staged_inserts: HashSet::new(),
            staged_deletes: HashSet::new(),
            inline_editor: None,
            on_action: None,
        }
    }

    pub fn with_action_handler(mut self, handler: GridActionHandler) -> Self {
        self.on_action = Some(handler);
        self
    }

    pub fn set_target_table(&mut self, target: Option<(String, String)>) {
        self.target_table = target;
    }

    pub fn clear(&mut self) {
        self.columns.clear();
        self.table_columns.clear();
        self.hidden_columns.clear();
        self.visible_columns.clear();
        self.selection_anchor = None;
        self.selection_end = None;
        self.is_selecting_drag = false;
        self.rows.clear();
        self.row_order.clear();
        self.active_sort = None;
        self.dirty_cells.clear();
        self.staged_inserts.clear();
        self.staged_deletes.clear();
        self.inline_editor = None;
    }

    pub fn set_inline_editor(&mut self, editor: Option<InlineCellEditor>) {
        self.inline_editor = editor;
    }

    pub fn inline_editor(&self) -> Option<&InlineCellEditor> {
        self.inline_editor.as_ref()
    }

    pub fn mark_cell_dirty(&mut self, actual_row: usize, col_ix: usize) {
        self.dirty_cells.insert((actual_row, col_ix));
    }

    pub fn unmark_cell_dirty(&mut self, actual_row: usize, col_ix: usize) {
        self.dirty_cells.remove(&(actual_row, col_ix));
    }

    pub fn push_staged_insert_row(&mut self, cells: Vec<CellValue>) -> usize {
        let idx = self.rows.len();
        self.rows.push(cells);
        self.row_order.push(idx);
        self.staged_inserts.insert(idx);
        idx
    }

    pub fn set_row_deleted(&mut self, actual_row: usize, deleted: bool) {
        if deleted {
            self.staged_deletes.insert(actual_row);
        } else {
            self.staged_deletes.remove(&actual_row);
        }
    }

    pub fn discard_staged_rows(&mut self, base_row_count: usize) {
        self.rows.truncate(base_row_count);
        self.row_order.retain(|&idx| idx < base_row_count);
        self.dirty_cells.clear();
        self.staged_inserts.clear();
        self.staged_deletes.clear();
    }

    pub fn clear_staged_marks(&mut self) {
        self.dirty_cells.clear();
        self.staged_inserts.clear();
        self.staged_deletes.clear();
    }

    pub fn set_columns(&mut self, columns: Vec<ColumnInfo>) {
        self.table_columns = columns
            .iter()
            .enumerate()
            .map(|(ix, col)| {
                let is_numeric = matches!(
                    col.type_name.as_str(),
                    "int2" | "int4" | "int8" | "float4" | "float8" | "numeric" | "oid"
                );
                let width = ((col.name.len().max(col.type_name.len()) + 4) * 9).clamp(110, 320);
                let mut c = Column::new(format!("col-{ix}"), col.name.clone())
                    .width(px(width as f32))
                    .min_width(px(64.))
                    .max_width(px(680.))
                    .p_0()
                    .sortable();
                if is_numeric {
                    c = c.text_right();
                }
                c
            })
            .collect();
        self.columns = columns;
        self.hidden_columns.clear();
        self.visible_columns = (0..self.columns.len()).collect();
        self.selection_anchor = None;
        self.selection_end = None;
        self.is_selecting_drag = false;
        self.rows.clear();
        self.row_order.clear();
        self.active_sort = None;
    }

    pub fn resolve_visible_cell(&self, vis_row: usize, vis_col: usize) -> Option<(usize, usize)> {
        let actual_row = *self.row_order.get(vis_row)?;
        let actual_col = *self.visible_columns.get(vis_col)?;
        Some((actual_row, actual_col))
    }

    pub fn selection_bounds(&self) -> Option<((usize, usize), (usize, usize))> {
        let (ar, ac) = self.selection_anchor?;
        let (er, ec) = self.selection_end?;
        if self.row_order.is_empty() || self.visible_columns.is_empty() {
            return None;
        }
        let max_r_bound = self.row_order.len() - 1;
        let max_c_bound = self.visible_columns.len() - 1;
        let r0 = ar.min(er).min(max_r_bound);
        let r1 = ar.max(er).min(max_r_bound);
        let c0 = ac.min(ec).min(max_c_bound);
        let c1 = ac.max(ec).min(max_c_bound);
        Some(((r0, c0), (r1, c1)))
    }

    pub fn selection_dimensions(&self) -> Option<(usize, usize)> {
        let ((r0, c0), (r1, c1)) = self.selection_bounds()?;
        Some((r1 - r0 + 1, c1 - c0 + 1))
    }

    #[cfg(test)]
    pub fn is_cell_selected(&self, row_ix: usize, vis_col_ix: usize) -> bool {
        let Some(((r0, c0), (r1, c1))) = self.selection_bounds() else {
            return false;
        };
        row_ix >= r0 && row_ix <= r1 && vis_col_ix >= c0 && vis_col_ix <= c1
    }

    #[cfg(test)]
    pub fn is_active_cell(&self, row_ix: usize, vis_col_ix: usize) -> bool {
        self.selection_end == Some((row_ix, vis_col_ix))
    }

    pub fn begin_selection(&mut self, row_ix: usize, vis_col_ix: usize, extend: bool) {
        if extend && self.selection_anchor.is_some() {
            self.selection_end = Some((row_ix, vis_col_ix));
            self.is_selecting_drag = true;
        } else {
            self.selection_anchor = Some((row_ix, vis_col_ix));
            self.selection_end = Some((row_ix, vis_col_ix));
            self.is_selecting_drag = true;
        }
    }

    pub fn extend_drag_selection(&mut self, row_ix: usize, vis_col_ix: usize) -> bool {
        if !self.is_selecting_drag {
            return false;
        }
        if self.selection_end == Some((row_ix, vis_col_ix)) {
            return false;
        }
        self.selection_end = Some((row_ix, vis_col_ix));
        true
    }

    pub fn end_drag_selection(&mut self) {
        self.is_selecting_drag = false;
    }

    pub fn set_selection_rect(&mut self, start: (usize, usize), end: (usize, usize)) {
        self.selection_anchor = Some(start);
        self.selection_end = Some(end);
        self.is_selecting_drag = false;
    }

    pub fn move_selection(&mut self, dr: isize, dc: isize, extend: bool) {
        if self.row_order.is_empty() || self.visible_columns.is_empty() {
            return;
        }
        let max_r = (self.row_order.len() - 1) as isize;
        let max_c = (self.visible_columns.len() - 1) as isize;
        let (cur_r, cur_c) = self.selection_end.unwrap_or((0, 0));
        let next_r = (cur_r as isize + dr).clamp(0, max_r) as usize;
        let next_c = (cur_c as isize + dc).clamp(0, max_c) as usize;
        self.selection_end = Some((next_r, next_c));
        if !extend || self.selection_anchor.is_none() {
            self.selection_anchor = Some((next_r, next_c));
        }
    }

    pub fn select_all(&mut self) {
        if self.row_order.is_empty() || self.visible_columns.is_empty() {
            return;
        }
        self.selection_anchor = Some((0, 0));
        self.selection_end = Some((self.row_order.len() - 1, self.visible_columns.len() - 1));
        self.is_selecting_drag = false;
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
        self.selection_end = None;
        self.is_selecting_drag = false;
    }

    /// Format the currently selected rectangular cell range as TSV (compatible with Excel/Sheets).
    /// Returns `(text, row_count, col_count)`.
    pub fn selected_range_as_tsv(&self) -> Option<(String, usize, usize)> {
        let ((r0, c0), (r1, c1)) = self.selection_bounds()?;
        let num_rows = r1 - r0 + 1;
        let num_cols = c1 - c0 + 1;
        if num_rows == 1 && num_cols == 1 {
            let (actual_r, actual_c) = self.resolve_visible_cell(r0, c0)?;
            let text = self
                .rows
                .get(actual_r)
                .and_then(|r| r.get(actual_c))
                .map(|c| {
                    if c.is_null() {
                        String::new()
                    } else {
                        c.display_text()
                    }
                })
                .unwrap_or_default();
            return Some((text, 1, 1));
        }

        let mut lines = Vec::with_capacity(num_rows);
        for r in r0..=r1 {
            let mut cols = Vec::with_capacity(num_cols);
            for c in c0..=c1 {
                let text = self
                    .resolve_visible_cell(r, c)
                    .and_then(|(ar, ac)| self.rows.get(ar).and_then(|row| row.get(ac)))
                    .map(|cell| {
                        if cell.is_null() {
                            String::new()
                        } else {
                            cell.display_text()
                                .replace('\t', " ")
                                .replace(['\r', '\n'], " ")
                        }
                    })
                    .unwrap_or_default();
                cols.push(text);
            }
            lines.push(cols.join("\t"));
        }
        Some((lines.join("\n"), num_rows, num_cols))
    }

    fn rebuild_visible_columns(&mut self) {
        self.visible_columns = (0..self.columns.len())
            .filter(|ix| !self.hidden_columns.contains(ix))
            .collect();
    }

    fn actual_col(&self, visible_col_ix: usize) -> Option<usize> {
        self.visible_columns.get(visible_col_ix).copied()
    }

    pub fn visible_column_count(&self) -> usize {
        self.visible_columns.len()
    }

    pub fn is_column_visible(&self, actual_col: usize) -> bool {
        !self.hidden_columns.contains(&actual_col)
    }

    /// Toggle visibility of a column by its actual index. Refuses to hide the last visible column.
    pub fn toggle_column_visibility(&mut self, actual_col: usize) {
        if actual_col >= self.columns.len() {
            return;
        }
        if self.hidden_columns.contains(&actual_col) {
            self.hidden_columns.remove(&actual_col);
        } else if self.visible_columns.len() > 1 {
            self.hidden_columns.insert(actual_col);
        }
        self.rebuild_visible_columns();
    }

    pub fn show_all_columns(&mut self) {
        self.hidden_columns.clear();
        self.rebuild_visible_columns();
    }

    pub fn append_rows(&mut self, mut batch: Vec<Vec<CellValue>>) {
        let start = self.rows.len();
        let added = batch.len();
        self.rows.append(&mut batch);
        self.row_order.extend(start..start + added);
        if let Some((col_ix, sort)) = self.active_sort {
            self.apply_sort(col_ix, sort);
        }
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }

    pub fn rows(&self) -> &[Vec<CellValue>] {
        &self.rows
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn get_row(&self, actual_row: usize) -> Option<&[CellValue]> {
        self.rows.get(actual_row).map(Vec::as_slice)
    }

    pub fn set_cell(&mut self, actual_row: usize, col_ix: usize, value: CellValue) {
        if let Some(row) = self.rows.get_mut(actual_row)
            && let Some(cell) = row.get_mut(col_ix)
        {
            *cell = value;
        }
    }

    fn apply_sort(&mut self, col_ix: usize, sort: ColumnSort) {
        match sort {
            ColumnSort::Default => {
                self.row_order = (0..self.rows.len()).collect();
                self.active_sort = None;
            }
            ColumnSort::Ascending => {
                let rows = &self.rows;
                self.row_order.sort_by(|&a, &b| {
                    let va = rows.get(a).and_then(|r| r.get(col_ix));
                    let vb = rows.get(b).and_then(|r| r.get(col_ix));
                    match (va, vb) {
                        (Some(x), Some(y)) => x.cmp_for_sort(y),
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => std::cmp::Ordering::Equal,
                    }
                });
                self.active_sort = Some((col_ix, sort));
            }
            ColumnSort::Descending => {
                let rows = &self.rows;
                self.row_order.sort_by(|&a, &b| {
                    let va = rows.get(a).and_then(|r| r.get(col_ix));
                    let vb = rows.get(b).and_then(|r| r.get(col_ix));
                    match (va, vb) {
                        (Some(x), Some(y)) => y.cmp_for_sort(x),
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => std::cmp::Ordering::Equal,
                    }
                });
                self.active_sort = Some((col_ix, sort));
            }
        }
    }

    fn row_as_tsv_by_actual(&self, actual_row: usize) -> Option<String> {
        let row = self.rows.get(actual_row)?;
        Some(
            row.iter()
                .map(|c| {
                    if c.is_null() {
                        String::new()
                    } else {
                        c.display_text()
                    }
                })
                .collect::<Vec<_>>()
                .join("\t"),
        )
    }

    fn row_as_json_by_actual(&self, actual_row: usize) -> Option<String> {
        let row = self.rows.get(actual_row)?;
        let mut obj = serde_json::Map::new();
        for (col, cell) in self.columns.iter().zip(row.iter()) {
            obj.insert(col.name.clone(), cell.to_json_value());
        }
        serde_json::to_string_pretty(&serde_json::Value::Object(obj)).ok()
    }

    fn row_as_markdown_by_actual(&self, actual_row: usize) -> Option<String> {
        let row = self.rows.get(actual_row)?;
        let headers = self
            .columns
            .iter()
            .map(|c| c.name.replace('|', "\\|"))
            .collect::<Vec<_>>()
            .join(" | ");
        let sep = self
            .columns
            .iter()
            .map(|_| "---")
            .collect::<Vec<_>>()
            .join(" | ");
        let vals = row
            .iter()
            .map(|c| c.display_text().replace('|', "\\|").replace('\n', " "))
            .collect::<Vec<_>>()
            .join(" | ");
        Some(format!("| {headers} |\n| {sep} |\n| {vals} |"))
    }

    fn row_as_sql_by_actual(&self, actual_row: usize) -> Option<String> {
        let row = self.rows.get(actual_row)?;
        let table_ref = match &self.target_table {
            Some((s, t)) => format!("{}.{}", quote_ident(s), quote_ident(t)),
            None => "\"table_name\"".into(),
        };
        let cols = self
            .columns
            .iter()
            .map(|c| quote_ident(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let vals = row
            .iter()
            .map(cell_to_sql_literal)
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!("INSERT INTO {table_ref} ({cols}) VALUES ({vals});"))
    }

    /// Format all currently loaded rows (respecting sort order and visible columns) as RFC 4180 CSV.
    pub fn all_rows_as_csv(&self) -> String {
        let mut out = String::new();
        let headers: Vec<String> = self
            .visible_columns
            .iter()
            .filter_map(|&c| self.columns.get(c))
            .map(|c| escape_csv_field(&c.name))
            .collect();
        out.push_str(&headers.join(","));
        for &actual_row in &self.row_order {
            let Some(row) = self.rows.get(actual_row) else {
                continue;
            };
            out.push('\n');
            let vals: Vec<String> = self
                .visible_columns
                .iter()
                .map(|&c| match row.get(c) {
                    Some(cell) if !cell.is_null() => escape_csv_field(&cell.display_text()),
                    _ => String::new(),
                })
                .collect();
            out.push_str(&vals.join(","));
        }
        out
    }

    /// Format all currently loaded rows (respecting sort order and visible columns) as TSV.
    pub fn all_rows_as_tsv(&self) -> String {
        let mut out = String::new();
        let headers: Vec<&str> = self
            .visible_columns
            .iter()
            .filter_map(|&c| self.columns.get(c))
            .map(|c| c.name.as_str())
            .collect();
        out.push_str(&headers.join("\t"));
        for &actual_row in &self.row_order {
            let Some(row) = self.rows.get(actual_row) else {
                continue;
            };
            out.push('\n');
            let vals: Vec<String> = self
                .visible_columns
                .iter()
                .map(|&c| match row.get(c) {
                    Some(cell) if !cell.is_null() => cell
                        .display_text()
                        .replace('\t', " ")
                        .replace(['\r', '\n'], " "),
                    _ => String::new(),
                })
                .collect();
            out.push_str(&vals.join("\t"));
        }
        out
    }

    /// Format all currently loaded rows (respecting sort order and visible columns) as a JSON array.
    pub fn all_rows_as_json(&self) -> String {
        let mut list = Vec::with_capacity(self.row_order.len());
        for &actual_row in &self.row_order {
            let Some(row) = self.rows.get(actual_row) else {
                continue;
            };
            let mut obj = serde_json::Map::new();
            for &c in &self.visible_columns {
                if let Some(col) = self.columns.get(c) {
                    let val = row
                        .get(c)
                        .map(CellValue::to_json_value)
                        .unwrap_or(serde_json::Value::Null);
                    obj.insert(col.name.clone(), val);
                }
            }
            list.push(serde_json::Value::Object(obj));
        }
        serde_json::to_string_pretty(&serde_json::Value::Array(list))
            .unwrap_or_else(|_| "[]".into())
    }

    /// Format all currently loaded rows (respecting sort order and visible columns) as SQL INSERTs.
    pub fn all_rows_as_sql_inserts(&self) -> String {
        let table_ref = match &self.target_table {
            Some((s, t)) => format!("{}.{}", quote_ident(s), quote_ident(t)),
            None => "\"table_name\"".into(),
        };
        let cols = self
            .visible_columns
            .iter()
            .filter_map(|&c| self.columns.get(c))
            .map(|c| quote_ident(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let mut lines = Vec::with_capacity(self.row_order.len());
        for &actual_row in &self.row_order {
            let Some(row) = self.rows.get(actual_row) else {
                continue;
            };
            let vals = self
                .visible_columns
                .iter()
                .map(|&c| {
                    row.get(c)
                        .map(cell_to_sql_literal)
                        .unwrap_or_else(|| "NULL".into())
                })
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("INSERT INTO {table_ref} ({cols}) VALUES ({vals});"));
        }
        lines.join("\n")
    }
}

fn escape_csv_field(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Parse clipboard text (single value or spreadsheet TSV grid) into rows of cell strings.
pub fn parse_clipboard_grid(text: &str) -> Vec<Vec<String>> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.strip_suffix('\n').unwrap_or(&normalized);
    trimmed
        .split('\n')
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect()
}

pub fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

pub fn cell_to_sql_literal(cell: &CellValue) -> String {
    match cell {
        CellValue::Null => "NULL".into(),
        CellValue::Bool(b) => b.to_string(),
        CellValue::Int(i) => i.to_string(),
        CellValue::Float(f) => f.to_string(),
        CellValue::Numeric(s) => s.clone(),
        _ => format!("'{}'", cell.display_text().replace('\'', "''")),
    }
}

fn try_pretty_json(cell: &CellValue) -> Option<String> {
    let raw = match cell {
        CellValue::Json(s) | CellValue::Text(s) => s.trim(),
        _ => return None,
    };
    if !(raw.starts_with('{') || raw.starts_with('[')) {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    serde_json::to_string_pretty(&val).ok()
}

impl TableDelegate for ResultTableDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        self.visible_columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.row_order.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        self.actual_col(col_ix)
            .and_then(|actual| self.table_columns.get(actual))
            .cloned()
            .unwrap_or_else(|| Column::new(format!("col-{col_ix}"), ""))
    }

    fn fit_column(
        &mut self,
        col_ix: usize,
        window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let actual_col = self.actual_col(col_ix)?;
        let col = self.columns.get(actual_col)?;
        let font = window.text_style().font();
        let header_font_size = px(12.0);
        let cell_font_size = px(14.0);
        let measure = |text: &str, size: Pixels| -> f32 {
            if text.is_empty() {
                return 0.0;
            }
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            f32::from(
                window
                    .text_system()
                    .shape_line(SharedString::from(text.to_string()), size, &[run], None)
                    .width,
            )
        };

        // Measure header (name + type + gap + sort icon space).
        let header_w = measure(&col.name, header_font_size)
            + measure(&col.type_name, header_font_size)
            + 48.0;

        // Scan up to 500 rows and measure the longest cell strings at cell font size.
        let mut longest_samples: Vec<String> = Vec::new();
        for row in self.rows.iter().take(500) {
            if let Some(cell) = row.get(actual_col) {
                let raw = cell.display_text();
                let first_line = raw.lines().next().unwrap_or("");
                let capped = if first_line.chars().count() > 96 {
                    let end = first_line
                        .char_indices()
                        .nth(96)
                        .map(|(i, _)| i)
                        .unwrap_or(first_line.len());
                    format!("{}…", &first_line[..end])
                } else {
                    first_line.to_string()
                };
                if longest_samples.len() < 5 {
                    longest_samples.push(capped);
                } else if let Some((min_idx, min_len)) = longest_samples
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (i, s.len()))
                    .min_by_key(|&(_, l)| l)
                    && capped.len() > min_len
                {
                    longest_samples[min_idx] = capped;
                }
            }
        }

        let max_cell_w = longest_samples
            .iter()
            .map(|s| measure(s, cell_font_size) + 16.0)
            .fold(0.0_f32, f32::max);

        let fitted = header_w.max(max_cell_w).clamp(64.0, 660.0);
        Some(px(fitted))
    }

    fn render_last_empty_col(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div().h_flex().w(px(56.)).h_full().flex_shrink_0()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let Some(actual_col) = self.actual_col(col_ix) else {
            return;
        };
        for (i, col) in self.table_columns.iter_mut().enumerate() {
            col.sort = Some(if i == actual_col {
                sort
            } else {
                ColumnSort::Default
            });
        }
        self.apply_sort(actual_col, sort);
        cx.notify();
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let actual_col = self.actual_col(col_ix).unwrap_or(col_ix);
        let (name, ty) = self
            .columns
            .get(actual_col)
            .map(|c| (c.name.clone(), c.type_name.clone()))
            .unwrap_or_default();

        div()
            .id(SharedString::from(format!("th-col-{col_ix}")))
            .h_flex()
            .px_2p5()
            .gap_1p5()
            .items_baseline()
            .w_full()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, ev: &MouseDownEvent, window, cx| {
                    if ev.click_count >= 2 {
                        cx.stop_propagation();
                        table.fit_col(col_ix, window, cx);
                    }
                }),
            )
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .child(name),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground.opacity(0.7))
                    .child(ty),
            )
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        vis_col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let col_ix = self.actual_col(vis_col_ix).unwrap_or(vis_col_ix);
        let actual_row = self.row_order.get(row_ix).copied().unwrap_or(row_ix);
        let cell = self
            .rows
            .get(actual_row)
            .and_then(|r| r.get(col_ix))
            .cloned()
            .unwrap_or(CellValue::Null);

        let col_name = self
            .columns
            .get(col_ix)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let is_null = cell.is_null();
        let is_num = cell.is_numeric();
        let full_text = if is_null {
            String::new()
        } else {
            cell.display_text()
        };
        let preview = if is_null {
            "NULL".to_string()
        } else if full_text.len() > 240 {
            format!("{}…", &full_text[..full_text.floor_char_boundary(240)])
        } else {
            full_text.clone()
        };

        let pretty_json = try_pretty_json(&cell);
        let sql_literal = cell_to_sql_literal(&cell);
        let row_tsv = self.row_as_tsv_by_actual(actual_row);
        let row_json = self.row_as_json_by_actual(actual_row);
        let row_md = self.row_as_markdown_by_actual(actual_row);
        let row_sql = self.row_as_sql_by_actual(actual_row);
        let is_table_viewer = self.target_table.is_some();

        let is_dirty = self.dirty_cells.contains(&(actual_row, col_ix));
        let is_staged_insert = self.staged_inserts.contains(&actual_row);
        let is_staged_delete = self.staged_deletes.contains(&actual_row);
        let inline_input = self.inline_editor.as_ref().and_then(|ed| {
            if ed.actual_row == actual_row && ed.actual_col == col_ix {
                Some(ed.input.clone())
            } else {
                None
            }
        });
        let sel_bounds = self.selection_bounds();
        let (is_selected, sel_top, sel_bottom, sel_left, sel_right) = match sel_bounds {
            Some(((r0, c0), (r1, c1)))
                if row_ix >= r0 && row_ix <= r1 && vis_col_ix >= c0 && vis_col_ix <= c1 =>
            {
                (
                    true,
                    row_ix == r0,
                    row_ix == r1,
                    vis_col_ix == c0,
                    vis_col_ix == c1,
                )
            }
            _ => (false, false, false, false, false),
        };
        let selected_tsv = self
            .selected_range_as_tsv()
            .filter(|(_, r, c)| *r * *c > 1);

        let on_action_dbl = self.on_action.clone();
        let on_action_menu = self.on_action.clone();
        let on_action_inline = self.on_action.clone();

        if let Some(input_entity) = inline_input {
            return div()
                .id(SharedString::from(format!("cell-edit-{row_ix}-{col_ix}")))
                .h_flex()
                .items_center()
                .w_full()
                .h_full()
                .px_1()
                .bg(theme.background)
                .border_2()
                .border_color(theme.table_active_border)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    let Some(handler) = &on_action_inline else {
                        return;
                    };
                    match ev.keystroke.key.as_str() {
                        "enter" => {
                            cx.stop_propagation();
                            handler(
                                GridAction::CommitInlineEdit {
                                    advance: Some((1, 0)),
                                    open_next: false,
                                },
                                window,
                                cx,
                            );
                        }
                        "tab" => {
                            cx.stop_propagation();
                            let dc = if ev.keystroke.modifiers.shift { -1 } else { 1 };
                            handler(
                                GridAction::CommitInlineEdit {
                                    advance: Some((0, dc)),
                                    open_next: true,
                                },
                                window,
                                cx,
                            );
                        }
                        "escape" => {
                            cx.stop_propagation();
                            handler(GridAction::CancelInlineEdit, window, cx);
                        }
                        _ => {}
                    }
                })
                .child(Input::new(&input_entity).xsmall().appearance(false))
                .into_any_element();
        }

        div()
            .id(SharedString::from(format!("cell-{row_ix}-{col_ix}")))
            .h_flex()
            .items_center()
            .when(is_num, |el| el.justify_end().text_right())
            .px_2p5()
            .w_full()
            .h_full()
            .overflow_hidden()
            .when(is_selected && !is_dirty && !is_staged_delete, |el| {
                el.bg(*theme.tokens.table_active)
                    .when(sel_top, |b| b.border_t_2())
                    .when(sel_bottom, |b| b.border_b_2())
                    .when(sel_left, |b| b.border_l_2())
                    .when(sel_right, |b| b.border_r_2())
                    .border_color(theme.table_active_border)
            })
            .when(is_staged_insert && !is_dirty && !is_selected, |el| {
                el.bg(theme.success.opacity(0.14))
            })
            .when(is_dirty, |el| {
                el.bg(theme.warning.opacity(0.20))
                    .border_l_2()
                    .border_color(theme.warning)
            })
            .when(is_staged_delete, |el| {
                el.bg(theme.danger.opacity(0.16))
                    .text_color(theme.danger)
                    .line_through()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, ev: &MouseDownEvent, _, cx| {
                    table
                        .delegate_mut()
                        .begin_selection(row_ix, vis_col_ix, ev.modifiers.shift);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |table, ev: &MouseMoveEvent, _, cx| {
                if ev.dragging() && table.delegate_mut().extend_drag_selection(row_ix, vis_col_ix) {
                    cx.notify();
                }
            }))
            .on_click(move |event, window, cx| {
                if event.click_count() == 2
                    && let Some(handler) = &on_action_dbl
                {
                    handler(
                        GridAction::StartInlineEdit {
                            vis_row: row_ix,
                            vis_col: vis_col_ix,
                            actual_row,
                            col_ix,
                        },
                        window,
                        cx,
                    );
                }
            })
            .context_menu(move |menu, window, cx| {
                let h = on_action_menu.clone();
                let copy_val = full_text.clone();
                let copy_col = col_name.clone();
                let copy_in = sql_literal.clone();
                let json_preview = pretty_json.clone();
                let q_col = quote_ident(&col_name);
                let sel_copy = selected_tsv.clone();

                // Quick Filter submenu
                let quick_filter_sub = PopupMenu::build(window, cx, |sub, _, _| {
                    let h1 = h.clone();
                    let h2 = h.clone();
                    let h3 = h.clone();
                    let h4 = h.clone();
                    let eq_clause = format!("{q_col} = {sql_literal}");
                    let neq_clause = format!("{q_col} <> {sql_literal}");
                    let null_clause = format!("{q_col} IS NULL");
                    let not_null_clause = format!("{q_col} IS NOT NULL");

                    sub.item(
                        PopupMenuItem::new(format!("= {sql_literal}"))
                            .disabled(is_null || !is_table_viewer)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h1 {
                                    handler(
                                        GridAction::QuickFilter {
                                            where_clause: eq_clause.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                    .item(
                        PopupMenuItem::new(format!("!= {sql_literal}"))
                            .disabled(is_null || !is_table_viewer)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h2 {
                                    handler(
                                        GridAction::QuickFilter {
                                            where_clause: neq_clause.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("IS NULL")
                            .disabled(!is_table_viewer)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h3 {
                                    handler(
                                        GridAction::QuickFilter {
                                            where_clause: null_clause.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                    .item(
                        PopupMenuItem::new("IS NOT NULL")
                            .disabled(!is_table_viewer)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h4 {
                                    handler(
                                        GridAction::QuickFilter {
                                            where_clause: not_null_clause.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                });

                let h_json = h.clone();
                let col_for_json = col_name.clone();
                let h_inline = h.clone();
                let h_edit = h.clone();
                let h_revert = h.clone();
                let h_null = h.clone();
                let h_paste = h.clone();
                let h_add = h.clone();
                let h_clone = h.clone();
                let h_del = h.clone();

                let tsv = row_tsv.clone();
                let json_row = row_json.clone();
                let md = row_md.clone();
                let sql_row = row_sql.clone();

                menu
                    .when_some(sel_copy, |m, (sel_tsv, r_cnt, c_cnt)| {
                        m.item(
                            PopupMenuItem::new(format!("Copy selected range ({r_cnt}×{c_cnt})"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        sel_tsv.clone(),
                                    ));
                                }),
                        )
                        .separator()
                    })
                    .item(
                        PopupMenuItem::new("View as JSON")
                            .disabled(json_preview.is_none())
                            .on_click(move |_, window, cx| {
                                if let (Some(handler), Some(content)) = (&h_json, &json_preview) {
                                    handler(
                                        GridAction::ViewJson {
                                            col_name: col_for_json.clone(),
                                            content: content.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                    .item(PopupMenuItem::new("Edit inline").on_click(
                        move |_, window, cx| {
                            if let Some(handler) = &h_inline {
                                handler(
                                    GridAction::StartInlineEdit {
                                        vis_row: row_ix,
                                        vis_col: vis_col_ix,
                                        actual_row,
                                        col_ix,
                                    },
                                    window,
                                    cx,
                                );
                            }
                        },
                    ))
                    .item(PopupMenuItem::new("Edit in modal…").on_click(
                        move |_, window, cx| {
                            if let Some(handler) = &h_edit {
                                handler(
                                    GridAction::EditCellModal { actual_row, col_ix },
                                    window,
                                    cx,
                                );
                            }
                        },
                    ))
                    .when(is_dirty, |m| {
                        m.item(PopupMenuItem::new("Revert cell").on_click(
                            move |_, window, cx| {
                                if let Some(handler) = &h_revert {
                                    handler(
                                        GridAction::RevertCell { actual_row, col_ix },
                                        window,
                                        cx,
                                    );
                                }
                            },
                        ))
                    })
                    .item(
                        PopupMenuItem::new("Set as NULL")
                            .disabled(is_null)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h_null {
                                    handler(
                                        GridAction::SetCellNull { actual_row, col_ix },
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                    .separator()
                    .item(PopupMenuItem::submenu("Quick Filter", quick_filter_sub))
                    .item(PopupMenuItem::new("Copy").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_val.clone()));
                    }))
                    .item(PopupMenuItem::new("Copy Column Name").on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_col.clone()));
                        },
                    ))
                    .item(PopupMenuItem::new("Copy as TSV for Excel").on_click(
                        move |_, _, cx| {
                            if let Some(s) = &tsv {
                                cx.write_to_clipboard(ClipboardItem::new_string(s.clone()));
                            }
                        },
                    ))
                    .item(PopupMenuItem::new("Copy as JSON").on_click(move |_, _, cx| {
                        if let Some(s) = &json_row {
                            cx.write_to_clipboard(ClipboardItem::new_string(s.clone()));
                        }
                    }))
                    .item(PopupMenuItem::new("Copy as Markdown").on_click(
                        move |_, _, cx| {
                            if let Some(s) = &md {
                                cx.write_to_clipboard(ClipboardItem::new_string(s.clone()));
                            }
                        },
                    ))
                    .item(PopupMenuItem::new("Copy as SQL").on_click(move |_, _, cx| {
                        if let Some(s) = &sql_row {
                            cx.write_to_clipboard(ClipboardItem::new_string(s.clone()));
                        }
                    }))
                    .item(PopupMenuItem::new("Copy for IN statement").on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_in.clone()));
                        },
                    ))
                    .separator()
                    .item(PopupMenuItem::new("Paste").on_click(move |_, window, cx| {
                        if let Some(handler) = &h_paste {
                            handler(GridAction::PasteCell { actual_row, col_ix }, window, cx);
                        }
                    }))
                    .separator()
                    .item(
                        PopupMenuItem::new("Add row")
                            .disabled(!is_table_viewer)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h_add {
                                    handler(GridAction::AddRow, window, cx);
                                }
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Clone row")
                            .disabled(!is_table_viewer)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h_clone {
                                    handler(GridAction::CloneRow { actual_row }, window, cx);
                                }
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Delete row")
                            .disabled(!is_table_viewer)
                            .on_click(move |_, window, cx| {
                                if let Some(handler) = &h_del {
                                    handler(GridAction::DeleteRow { actual_row }, window, cx);
                                }
                            }),
                    )
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .text_xs()
                    .when(is_null, |l| {
                        l.italic().text_color(theme.muted_foreground.opacity(0.6))
                    })
                    .child(preview),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn column_visibility_and_csv_copy_respect_hidden_columns() {
        let mut d = ResultTableDelegate::new();
        d.set_columns(vec![
            ColumnInfo {
                name: "id".into(),
                type_name: "int4".into(),
            },
            ColumnInfo {
                name: "title".into(),
                type_name: "text".into(),
            },
            ColumnInfo {
                name: "notes".into(),
                type_name: "text".into(),
            },
        ]);
        d.append_rows(vec![vec![
            CellValue::Int(1),
            CellValue::Text("Hello, \"World\"".into()),
            CellValue::Null,
        ]]);

        assert_eq!(d.visible_column_count(), 3);
        d.toggle_column_visibility(2);
        assert_eq!(d.visible_column_count(), 2);
        assert!(!d.is_column_visible(2));

        let csv = d.all_rows_as_csv();
        assert_eq!(csv, "id,title\n1,\"Hello, \"\"World\"\"\"");

        // Refuses to hide the last remaining column.
        d.toggle_column_visibility(1);
        assert_eq!(d.visible_column_count(), 1);
        d.toggle_column_visibility(0);
        assert_eq!(d.visible_column_count(), 1);

        d.show_all_columns();
        assert_eq!(d.visible_column_count(), 3);
    }

    #[::core::prelude::v1::test]
    fn spreadsheet_range_selection_copy_and_paste_grid_parsing() {
        let mut d = ResultTableDelegate::new();
        d.set_columns(vec![
            ColumnInfo {
                name: "a".into(),
                type_name: "int4".into(),
            },
            ColumnInfo {
                name: "b".into(),
                type_name: "text".into(),
            },
            ColumnInfo {
                name: "c".into(),
                type_name: "text".into(),
            },
        ]);
        d.append_rows(vec![
            vec![
                CellValue::Int(1),
                CellValue::Text("alpha".into()),
                CellValue::Text("x".into()),
            ],
            vec![
                CellValue::Int(2),
                CellValue::Text("beta".into()),
                CellValue::Null,
            ],
        ]);

        // Drag select from (1, 2) back to (0, 1) — bounds normalize automatically.
        d.begin_selection(1, 2, false);
        assert!(d.extend_drag_selection(0, 1));
        d.end_drag_selection();
        assert_eq!(d.selection_dimensions(), Some((2, 2)));
        assert!(d.is_cell_selected(0, 1));
        assert!(d.is_active_cell(0, 1));
        assert!(d.is_cell_selected(1, 2));
        assert!(!d.is_cell_selected(0, 0));

        let (tsv, r, c) = d.selected_range_as_tsv().expect("tsv");
        assert_eq!((r, c), (2, 2));
        assert_eq!(tsv, "alpha\tx\nbeta\t");

        let parsed = parse_clipboard_grid("10\tfoo\r\n20\tbar\r\n");
        assert_eq!(
            parsed,
            vec![
                vec!["10".to_string(), "foo".to_string()],
                vec!["20".to_string(), "bar".to_string()],
            ]
        );
    }
}
