use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{CellValue, ColumnInfo};

/// Actions triggered from a cell double-click or cell right-click context menu.
#[derive(Clone, Debug)]
pub enum GridAction {
    EditCell { actual_row: usize, col_ix: usize },
    ViewJson { col_name: String, content: String },
    SetCellNull { actual_row: usize, col_ix: usize },
    PasteCell { actual_row: usize, col_ix: usize },
    QuickFilter { where_clause: String },
    AddRow,
    CloneRow { actual_row: usize },
    DeleteRow { actual_row: usize },
}

pub type GridActionHandler = Rc<dyn Fn(GridAction, &mut Window, &mut App)>;

/// Virtualized `gpui-component` TableDelegate backing the Queryn result grid.
pub struct ResultTableDelegate {
    columns: Vec<ColumnInfo>,
    table_columns: Vec<Column>,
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
            rows: Vec::new(),
            row_order: Vec::new(),
            active_sort: None,
            target_table: None,
            dirty_cells: HashSet::new(),
            staged_inserts: HashSet::new(),
            staged_deletes: HashSet::new(),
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
        self.rows.clear();
        self.row_order.clear();
        self.active_sort = None;
        self.dirty_cells.clear();
        self.staged_inserts.clear();
        self.staged_deletes.clear();
    }

    pub fn mark_cell_dirty(&mut self, actual_row: usize, col_ix: usize) {
        self.dirty_cells.insert((actual_row, col_ix));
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
                    .sortable();
                if is_numeric {
                    c = c.text_right();
                }
                c
            })
            .collect();
        self.columns = columns;
        self.rows.clear();
        self.row_order.clear();
        self.active_sort = None;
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
        self.table_columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.row_order.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        self.table_columns
            .get(col_ix)
            .cloned()
            .unwrap_or_else(|| Column::new(format!("col-{col_ix}"), ""))
    }

    fn fit_column(
        &mut self,
        col_ix: usize,
        window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let col = self.columns.get(col_ix)?;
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
            if let Some(cell) = row.get(col_ix) {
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
        for (i, col) in self.table_columns.iter_mut().enumerate() {
            col.sort = Some(if i == col_ix {
                sort
            } else {
                ColumnSort::Default
            });
        }
        self.apply_sort(col_ix, sort);
        cx.notify();
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (name, ty) = self
            .columns
            .get(col_ix)
            .map(|c| (c.name.clone(), c.type_name.clone()))
            .unwrap_or_default();

        div()
            .id(SharedString::from(format!("th-col-{col_ix}")))
            .h_flex()
            .gap_1p5()
            .items_baseline()
            .w_full()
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
            .child(Label::new(name).text_xs().font_semibold())
            .child(
                Label::new(ty)
                    .text_xs()
                    .text_color(theme.muted_foreground.opacity(0.7)),
            )
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme();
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

        let on_action_dbl = self.on_action.clone();
        let on_action_menu = self.on_action.clone();

        div()
            .id(SharedString::from(format!("cell-{row_ix}-{col_ix}")))
            .w_full()
            .h_full()
            .truncate()
            .when(is_num, |el| el.text_right())
            .when(is_staged_insert && !is_dirty, |el| {
                el.bg(theme.success.opacity(0.14))
            })
            .when(is_dirty, |el| {
                el.bg(theme.warning.opacity(0.20))
                    .border_l_2()
                    .border_color(theme.warning)
                    .pl_1()
            })
            .when(is_staged_delete, |el| {
                el.bg(theme.danger.opacity(0.16))
                    .text_color(theme.danger)
                    .line_through()
            })
            .on_click(move |event, window, cx| {
                if event.click_count() == 2
                    && let Some(handler) = &on_action_dbl
                {
                    handler(GridAction::EditCell { actual_row, col_ix }, window, cx);
                }
            })
            .context_menu(move |menu, window, cx| {
                let h = on_action_menu.clone();
                let copy_val = full_text.clone();
                let copy_col = col_name.clone();
                let copy_in = sql_literal.clone();
                let json_preview = pretty_json.clone();
                let q_col = quote_ident(&col_name);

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
                let h_edit = h.clone();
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
                    .item(PopupMenuItem::new("Edit in modal").on_click(
                        move |_, window, cx| {
                            if let Some(handler) = &h_edit {
                                handler(GridAction::EditCell { actual_row, col_ix }, window, cx);
                            }
                        },
                    ))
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
                Label::new(preview)
                    .text_xs()
                    .when(is_null, |l| {
                        l.italic().text_color(theme.muted_foreground.opacity(0.6))
                    }),
            )
            .into_any_element()
    }
}
