use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{
    AppSettings, CellValue, ColumnInfo, ColumnMeta, DEFAULT_ROW_LIMIT, DbConnection, ExplainPlan,
    HoveredRelation, ObjectKind, QueryEvent, QuerySummary, SqlDialectKind, StagedMutation,
    TypedParam, extract_executable_sql, find_unsafe_mutation_without_where,
    format_sql as format_sql_text, is_read_only_sql, split_statements,
};
use uuid::Uuid;

use crate::runtime;
use crate::ui::result_grid::{
    GridAction, InlineCellEditor, ResultTableDelegate, parse_clipboard_grid,
};
use crate::ui::schema_browser::SchemaBrowserView;
use crate::ui::sql_completion::SqlCompletionProvider;
use crate::ui::sql_gutter::SqlRunGutter;
use crate::ui::sql_hover::{HoverZones, SqlHoverProvider, TableHoverInfo, TableHoverOverlay};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Error,
    Info,
}

/// Events emitted by a [`QueryTab`] so the workspace can record query history, trigger export,
/// or display toast notifications.
#[derive(Clone, Debug)]
pub enum QueryTabEvent {
    QueryFinished {
        connection_id: Uuid,
        connection_name: String,
        sql: String,
        duration_ms: i64,
        status: String,
        row_count: Option<i64>,
        error_message: Option<String>,
    },
    ExportRequested {
        format: ExportFormat,
    },
    Notify {
        kind: ToastKind,
        title: String,
        message: String,
    },
    ConfirmUnsafeQuery {
        reason: String,
        sql: String,
    },
    SaveQueryRequested {
        default_name: String,
        sql: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResultViewMode {
    Grid,
    Plan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxState {
    Idle,
    InTransaction,
    Aborted,
}

#[derive(Clone, Debug)]
struct ResultSetSnapshot {
    label: String,
    columns: Vec<ColumnInfo>,
    rows: Vec<Vec<CellValue>>,
    summary: QuerySummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyResultsFormat {
    Csv,
    Json,
    Tsv,
    SqlInsert,
}

impl EventEmitter<QueryTabEvent> for QueryTab {}

/// Optional server-side table viewer state (filter, sort, pagination, and PK-based editing).
pub struct TableViewerState {
    pub schema: String,
    pub table: String,
    pub pk_columns: Vec<String>,
    pub page: usize,
    pub page_size: usize,
    pub where_input: Entity<InputState>,
    pub order_input: Entity<InputState>,
}

/// Staged local cell/row edits for a Table Viewer tab, committed atomically in one transaction.
#[derive(Default)]
struct StagedEdits {
    /// Original row count before any staged insert rows were appended.
    base_row_count: Option<usize>,
    /// Original cell values before the first edit of `(actual_row, col_ix)`.
    original_cells: HashMap<(usize, usize), CellValue>,
    /// Edited cell values on existing rows (`actual_row < base_row_count`).
    edited_cells: HashMap<(usize, usize), CellValue>,
    /// Actual row indices of newly staged insert/clone rows (`actual_row >= base_row_count`).
    inserted_rows: Vec<usize>,
    /// Existing row indices staged for deletion.
    deleted_rows: HashSet<usize>,
    is_committing: bool,
}

impl StagedEdits {
    fn clear(&mut self) {
        self.base_row_count = None;
        self.original_cells.clear();
        self.edited_cells.clear();
        self.inserted_rows.clear();
        self.deleted_rows.clear();
        self.is_committing = false;
    }

    fn pending_count(&self) -> usize {
        self.edited_cells
            .keys()
            .filter(|(r, _)| !self.deleted_rows.contains(r))
            .count()
            + self.inserted_rows.len()
            + self.deleted_rows.len()
    }
}

/// State and view for a single SQL editor + result grid tab.
pub struct QueryTab {
    pub id: Uuid,
    pub title: String,
    pub connection_id: Option<Uuid>,
    shared_completion_target: Arc<RwLock<Option<(Uuid, String)>>>,
    schema_browser: WeakEntity<SchemaBrowserView>,
    table_hover: Option<TableHoverInfo>,
    hover_zones: HoverZones,
    hover_seq: u64,
    pub connection_name: Option<String>,
    pub database_name: Option<String>,
    pub connection: Option<Arc<dyn DbConnection>>,
    pub editor_state: Entity<EditorState>,
    pub table_state: Entity<TableState<ResultTableDelegate>>,
    grid_focus_handle: FocusHandle,
    pub table_viewer: Option<TableViewerState>,
    staged_edits: StagedEdits,
    pub is_running: bool,
    pub default_row_limit: usize,
    pub row_limit: usize,
    pub last_executed_sql: Option<String>,
    pub summary: Option<QuerySummary>,
    pub error_message: Option<String>,
    explain_plan: Option<ExplainPlan>,
    explain_is_analyze: bool,
    active_result_view: ResultViewMode,
    auto_commit: bool,
    tx_state: TxState,
    result_sets: Vec<ResultSetSnapshot>,
    active_result_set: usize,
    running_task: Option<Task<()>>,
}

/// Optional active connection bound to a query tab.
#[derive(Clone, Default)]
pub struct TabConnectionBinding {
    pub id: Option<Uuid>,
    pub name: Option<String>,
    pub database: Option<String>,
    pub connection: Option<Arc<dyn DbConnection>>,
}

impl QueryTab {
    pub fn new(
        title: impl Into<String>,
        initial_sql: impl Into<String>,
        binding: TabConnectionBinding,
        schema_browser: WeakEntity<SchemaBrowserView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_sql = initial_sql.into();
        let initial_target = binding
            .id
            .zip(binding.database.clone().or_else(|| {
                binding
                    .connection
                    .as_ref()
                    .map(|c| c.database_name().to_string())
            }));
        let shared_completion_target = Arc::new(RwLock::new(initial_target));
        let provider = Rc::new(SqlCompletionProvider::new(
            schema_browser.clone(),
            shared_completion_target.clone(),
        ));
        let tab_weak = cx.entity().downgrade();
        let tab_weak_hover = tab_weak.clone();
        let hover_zones = HoverZones::default();
        let hover_provider = Rc::new(SqlHoverProvider::new(
            Rc::new(move |hovered, cx| {
                if let Some(tab) = tab_weak_hover.upgrade() {
                    tab.update(cx, |this, cx| this.handle_editor_hover(hovered, cx));
                }
            }),
            hover_zones.clone(),
        ));
        let editor_state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .searchable(true)
                .placeholder("Write SQL here… (Ctrl+Enter to run)");
            if !initial_sql.is_empty() {
                state = state.default_value(initial_sql);
            }
            state.lsp_mut().completion_provider = Some(provider);
            state.lsp_mut().hover_provider = Some(hover_provider);
            state
        });

        let delegate = ResultTableDelegate::new().with_action_handler(Rc::new(
            move |action, window, cx| {
                if let Some(tab) = tab_weak.upgrade() {
                    tab.update(cx, |this, cx| this.handle_grid_action(action, window, cx));
                }
            },
        ));

        let table_state = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .col_resizable(true)
                .sortable(true)
                .cell_selectable(false)
        });

        let database_name = binding.database.or_else(|| {
            binding
                .connection
                .as_ref()
                .map(|c| c.database_name().to_string())
        });

        Self {
            id: Uuid::new_v4(),
            title: title.into(),
            connection_id: binding.id,
            shared_completion_target,
            schema_browser,
            table_hover: None,
            hover_zones,
            hover_seq: 0,
            connection_name: binding.name,
            database_name,
            connection: binding.connection,
            editor_state,
            table_state,
            grid_focus_handle: cx.focus_handle(),
            table_viewer: None,
            staged_edits: StagedEdits::default(),
            is_running: false,
            default_row_limit: DEFAULT_ROW_LIMIT,
            row_limit: DEFAULT_ROW_LIMIT,
            last_executed_sql: None,
            summary: None,
            error_message: None,
            explain_plan: None,
            explain_is_analyze: false,
            active_result_view: ResultViewMode::Grid,
            auto_commit: true,
            tx_state: TxState::Idle,
            result_sets: Vec::new(),
            active_result_set: 0,
            running_task: None,
        }
    }

    pub fn clear_table_hover(&mut self, cx: &mut Context<Self>) {
        self.hover_seq = self.hover_seq.wrapping_add(1);
        self.hover_zones.clear();
        if self.table_hover.take().is_some() {
            cx.notify();
        }
    }

    fn handle_editor_hover(&mut self, hovered: Option<HoveredRelation>, cx: &mut Context<Self>) {
        let Some(hovered) = hovered else {
            self.clear_table_hover(cx);
            return;
        };

        if let Some(existing) = &self.table_hover
            && existing.symbol_range == hovered.byte_range
            && existing.table.eq_ignore_ascii_case(&hovered.table)
        {
            return;
        }

        let Some(conn) = self.connection.clone() else {
            self.clear_table_hover(cx);
            return;
        };
        let conn_id = self.connection_id;
        let db_name = self
            .database_name
            .clone()
            .unwrap_or_else(|| conn.database_name().to_string());

        // 1. Try the schema browser's in-memory cache first for instant display.
        let mut resolved_schema: Option<String> = hovered.schema.clone();
        let mut resolved_table: String = hovered.table.clone();
        let mut kind_label: &'static str = "table";
        let mut cached_columns: Option<Vec<ColumnMeta>> = None;

        if let (Some(cid), Some(sb)) = (conn_id, self.schema_browser.upgrade()) {
            let sb_ref = sb.read(cx);
            if let Some(cache) = sb_ref.schema_cache(cid, &db_name) {
                for ((schema, kind), objs) in &cache.objects {
                    if !matches!(
                        kind,
                        ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
                    ) {
                        continue;
                    }
                    if let Some(req_schema) = &hovered.schema
                        && !schema.eq_ignore_ascii_case(req_schema)
                    {
                        continue;
                    }
                    if let Some(obj) = objs
                        .iter()
                        .find(|o| o.name.eq_ignore_ascii_case(&hovered.table))
                    {
                        resolved_schema = Some(schema.clone());
                        resolved_table = obj.name.clone();
                        kind_label = match kind {
                            ObjectKind::Table => "table",
                            ObjectKind::View => "view",
                            ObjectKind::MaterializedView => "materialized view",
                            ObjectKind::Function => "function",
                        };
                        break;
                    }
                }

                // Look up columns by exact or case-insensitive (schema, table) key.
                for ((schema, tbl), cols) in &cache.columns {
                    if !tbl.eq_ignore_ascii_case(&resolved_table) {
                        continue;
                    }
                    if let Some(req_schema) = &resolved_schema
                        && !schema.eq_ignore_ascii_case(req_schema)
                    {
                        continue;
                    }
                    if !cols.is_empty() {
                        resolved_schema = Some(schema.clone());
                        resolved_table = tbl.clone();
                        cached_columns = Some(cols.clone());
                        break;
                    }
                }
            }
        }

        let schema_name = resolved_schema.unwrap_or_else(|| match conn.sql_dialect_kind() {
            SqlDialectKind::PostgreSql => "public".to_string(),
            SqlDialectKind::Sqlite => "main".to_string(),
            SqlDialectKind::MySql => db_name.clone(),
        });

        if let Some(columns) = cached_columns {
            self.hover_seq = self.hover_seq.wrapping_add(1);
            self.table_hover = Some(TableHoverInfo {
                symbol_range: hovered.byte_range,
                schema: schema_name,
                table: resolved_table,
                kind_label: kind_label.to_string(),
                columns,
            });
            cx.notify();
            return;
        }

        // 2. Not cached yet: fetch columns lazily off the GPUI thread.
        self.hover_seq = self.hover_seq.wrapping_add(1);
        let seq = self.hover_seq;
        let symbol_range = hovered.byte_range;
        let schema_for_query = schema_name.clone();
        let table_for_query = resolved_table.clone();

        cx.spawn(async move |this, cx| {
            let res = runtime::run_on_tokio(async move {
                conn.list_columns(&schema_for_query, &table_for_query).await
            })
            .await;

            let _ = this.update(cx, |tab, cx| {
                if tab.hover_seq != seq {
                    return;
                }
                match res {
                    Ok(columns) if !columns.is_empty() => {
                        if let (Some(cid), Some(sb)) = (conn_id, tab.schema_browser.upgrade()) {
                            sb.update(cx, |sb, _| {
                                sb.cache_columns(
                                    cid,
                                    &db_name,
                                    schema_name.clone(),
                                    resolved_table.clone(),
                                    columns.clone(),
                                );
                            });
                        }
                        tab.table_hover = Some(TableHoverInfo {
                            symbol_range,
                            schema: schema_name,
                            table: resolved_table,
                            kind_label: kind_label.to_string(),
                            columns,
                        });
                        cx.notify();
                    }
                    _ => {
                        tab.clear_table_hover(cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn enable_table_viewer(
        &mut self,
        schema: String,
        table: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let where_input = cx.new(|cx| InputState::new(window, cx).placeholder("WHERE clause (e.g. id > 10)"));
        let order_input = cx.new(|cx| InputState::new(window, cx).placeholder("ORDER BY (e.g. id DESC)"));
        self.table_state.update(cx, |tbl, _| {
            tbl.delegate_mut()
                .set_target_table(Some((schema.clone(), table.clone())));
        });
        self.table_viewer = Some(TableViewerState {
            schema: schema.clone(),
            table: table.clone(),
            pk_columns: Vec::new(),
            page: 0,
            page_size: 100,
            where_input,
            order_input,
        });

        // Fetch primary key columns in the background for safe UPDATE / DELETE commits.
        if let Some(pg) = self.connection.clone() {
            cx.spawn(async move |this, cx| {
                let res = runtime::run_on_tokio(async move {
                    pg.list_columns(&schema, &table).await
                })
                .await;
                if let Ok(cols) = res {
                    let pks: Vec<String> = cols
                        .into_iter()
                        .filter(|c| c.is_primary_key)
                        .map(|c| c.name)
                        .collect();
                    let _ = this.update(cx, |tab, _| {
                        if let Some(tv) = &mut tab.table_viewer {
                            tv.pk_columns = pks;
                        }
                    });
                }
            })
            .detach();
        }

        self.run_table_viewer_page(window, cx);
    }

    fn handle_grid_action(
        &mut self,
        action: GridAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            GridAction::StartInlineEdit {
                vis_row,
                vis_col,
                actual_row,
                col_ix,
            } => {
                self.start_inline_cell_edit(vis_row, vis_col, actual_row, col_ix, window, cx);
            }
            GridAction::CommitInlineEdit { advance, open_next } => {
                self.commit_inline_cell_edit(advance, open_next, window, cx);
            }
            GridAction::CancelInlineEdit => {
                self.cancel_inline_cell_edit(window, cx);
            }
            GridAction::EditCellModal { actual_row, col_ix } => {
                self.commit_inline_cell_edit(None, false, window, cx);
                self.open_edit_cell_modal(actual_row, col_ix, window, cx);
            }
            GridAction::RevertCell { actual_row, col_ix } => {
                self.revert_single_cell(actual_row, col_ix, cx);
            }
            GridAction::ViewJson { col_name, content } => {
                let editor = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("json")
                        .line_number(true)
                        .default_value(content)
                });
                window.open_dialog(cx, move |dialog, _, _| {
                    dialog
                        .title(format!("JSON Viewer — {col_name}"))
                        .w(px(620.))
                        .child(
                            div()
                                .h(px(360.))
                                .w_full()
                                .child(Editor::new(&editor).h(relative(1.)).readonly(true)),
                        )
                });
            }
            GridAction::SetCellNull { actual_row, col_ix } => {
                self.commit_cell_update(actual_row, col_ix, CellValue::Null, cx);
            }
            GridAction::PasteCell { actual_row, col_ix } => {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                {
                    let val = self.parse_cell_input(col_ix, &text, cx);
                    self.commit_cell_update(actual_row, col_ix, val, cx);
                }
            }
            GridAction::QuickFilter { where_clause } => {
                if let Some(tv) = &mut self.table_viewer {
                    tv.where_input
                        .update(cx, |s, cx| s.set_value(where_clause, window, cx));
                    tv.page = 0;
                    self.run_table_viewer_page(window, cx);
                }
            }
            GridAction::AddRow => {
                self.add_default_row(window, cx);
            }
            GridAction::CloneRow { actual_row } => {
                self.clone_row(actual_row, window, cx);
            }
            GridAction::DeleteRow { actual_row } => {
                self.confirm_delete_row(actual_row, window, cx);
            }
        }
    }

    fn parse_cell_input(&self, col_ix: usize, raw: &str, cx: &App) -> CellValue {
        let ty = self
            .table_state
            .read(cx)
            .delegate()
            .columns()
            .get(col_ix)
            .map(|c| c.type_name.as_str())
            .unwrap_or("text");
        match ty {
            "bool" => match raw.trim().to_ascii_lowercase().as_str() {
                "true" | "t" | "1" => CellValue::Bool(true),
                "false" | "f" | "0" => CellValue::Bool(false),
                _ => CellValue::Text(raw.to_string()),
            },
            "int2" | "int4" | "int8" | "oid" => raw
                .trim()
                .parse::<i64>()
                .map(CellValue::Int)
                .unwrap_or_else(|_| CellValue::Text(raw.to_string())),
            "float4" | "float8" => raw
                .trim()
                .parse::<f64>()
                .map(CellValue::Float)
                .unwrap_or_else(|_| CellValue::Text(raw.to_string())),
            "numeric" => CellValue::Numeric(raw.trim().to_string()),
            "json" | "jsonb" => CellValue::Json(raw.to_string()),
            _ => CellValue::Text(raw.to_string()),
        }
    }

    fn open_edit_cell_modal(
        &mut self,
        actual_row: usize,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (col_name, col_type, current_val) = {
            let table = self.table_state.read(cx);
            let del = table.delegate();
            let col = del.columns().get(col_ix);
            let name = col.map(|c| c.name.clone()).unwrap_or_default();
            let ty = col.map(|c| c.type_name.clone()).unwrap_or_default();
            let val = del
                .get_row(actual_row)
                .and_then(|r| r.get(col_ix))
                .cloned()
                .unwrap_or(CellValue::Null);
            (name, ty, val)
        };

        let initial_text = if current_val.is_null() {
            String::new()
        } else {
            current_val.display_text()
        };
        let is_editable_table = self.table_viewer.is_some();
        let textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Enter value…")
                .default_value(initial_text)
        });
        let tab_entity = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, _, cx| {
            let textarea = textarea.clone();
            let tab_save = tab_entity.clone();
            let tab_null = tab_entity.clone();
            let theme = cx.theme();

            dialog
                .title(format!("Edit Cell — {col_name} ({col_type})"))
                .w(px(540.))
                .child(
                    div()
                        .v_flex()
                        .gap_3()
                        .child(Textarea::new(&textarea).h(px(180.)))
                        .when(!is_editable_table, |el| {
                            el.child(
                                Label::new(
                                    "Preview mode: changes update the grid locally. Open a table from the Schema Browser to commit edits to the database.",
                                )
                                .text_xs()
                                .text_color(theme.muted_foreground),
                            )
                        })
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .pt_1()
                                .child(
                                    Button::new("cell-edit-null")
                                        .secondary()
                                        .small()
                                        .label("Set as NULL")
                                        .on_click(move |_, window, cx| {
                                            if let Some(tab) = tab_null.upgrade() {
                                                tab.update(cx, |this, cx| {
                                                    this.commit_cell_update(
                                                        actual_row,
                                                        col_ix,
                                                        CellValue::Null,
                                                        cx,
                                                    );
                                                });
                                            }
                                            window.close_dialog(cx);
                                        }),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("cell-edit-cancel")
                                                .ghost()
                                                .small()
                                                .label("Cancel")
                                                .on_click(|_, window, cx| {
                                                    window.close_dialog(cx);
                                                }),
                                        )
                                        .child(
                                            Button::new("cell-edit-save")
                                                .primary()
                                                .small()
                                                .label(if is_editable_table {
                                                    "Stage Edit"
                                                } else {
                                                    "Apply"
                                                })
                                                .on_click({
                                                    let textarea = textarea.clone();
                                                    move |_, window, cx| {
                                                        let new_text =
                                                            textarea.read(cx).value().to_string();
                                                        if let Some(tab) = tab_save.upgrade() {
                                                            tab.update(cx, |this, cx| {
                                                                let val = this.parse_cell_input(
                                                                    col_ix, &new_text, cx,
                                                                );
                                                                this.commit_cell_update(
                                                                    actual_row, col_ix, val, cx,
                                                                );
                                                            });
                                                        }
                                                        window.close_dialog(cx);
                                                    }
                                                }),
                                        ),
                                ),
                        ),
                )
        });
    }

    /// Build parameterized PK (or original-row) predicates for a row, using original cell values
    /// so editing a PK cell still targets the original row cleanly.
    fn build_row_predicates(
        &self,
        actual_row: usize,
        cx: &App,
    ) -> Option<Vec<(String, TypedParam)>> {
        let tv = self.table_viewer.as_ref()?;
        let table = self.table_state.read(cx);
        let del = table.delegate();
        let row = del.get_row(actual_row)?;
        let cols = del.columns();

        let original_or_current = |col_ix: usize| -> &CellValue {
            self.staged_edits
                .original_cells
                .get(&(actual_row, col_ix))
                .unwrap_or(&row[col_ix])
        };

        let mut predicates = Vec::new();
        if !tv.pk_columns.is_empty() {
            for pk in &tv.pk_columns {
                let col_ix = cols.iter().position(|c| c.name == *pk)?;
                let val = original_or_current(col_ix);
                predicates.push((
                    pk.clone(),
                    TypedParam::from_cell(val, cols[col_ix].type_name.clone()),
                ));
            }
        } else {
            for (col_ix, col) in cols.iter().enumerate() {
                if col_ix < row.len() {
                    let val = original_or_current(col_ix);
                    predicates.push((
                        col.name.clone(),
                        TypedParam::from_cell(val, col.type_name.clone()),
                    ));
                }
            }
        }

        if predicates.is_empty() {
            None
        } else {
            Some(predicates)
        }
    }

    fn build_staged_mutations(&self, cx: &App) -> Result<Vec<StagedMutation>, String> {
        let Some(tv) = &self.table_viewer else {
            return Err("Staged edits are only supported in Table Viewer tabs.".into());
        };
        let table = self.table_state.read(cx);
        let del = table.delegate();
        let cols = del.columns();

        let mut mutations = Vec::new();

        // 1. Staged UPDATEs (grouped by row so multiple edited cells on one row become 1 UPDATE).
        let mut updates_by_row: BTreeMap<usize, Vec<(usize, CellValue)>> = BTreeMap::new();
        for (&(row_ix, col_ix), val) in &self.staged_edits.edited_cells {
            if self.staged_edits.deleted_rows.contains(&row_ix) {
                continue;
            }
            updates_by_row
                .entry(row_ix)
                .or_default()
                .push((col_ix, val.clone()));
        }
        for (row_ix, mut edits) in updates_by_row {
            edits.sort_by_key(|(c, _)| *c);
            let Some(predicates) = self.build_row_predicates(row_ix, cx) else {
                return Err(format!("Cannot identify row #{} for UPDATE.", row_ix + 1));
            };
            let assignments: Vec<(String, TypedParam)> = edits
                .into_iter()
                .filter_map(|(col_ix, val)| {
                    let col = cols.get(col_ix)?;
                    Some((
                        col.name.clone(),
                        TypedParam::from_cell(&val, col.type_name.clone()),
                    ))
                })
                .collect();
            if !assignments.is_empty() {
                mutations.push(StagedMutation::Update {
                    schema: tv.schema.clone(),
                    table: tv.table.clone(),
                    assignments,
                    predicates,
                });
            }
        }

        // 2. Staged INSERTs.
        for &row_ix in &self.staged_edits.inserted_rows {
            let Some(row) = del.get_row(row_ix) else {
                continue;
            };
            let mut insert_cols = Vec::new();
            for (col_ix, col) in cols.iter().enumerate() {
                if let Some(val) = row.get(col_ix) {
                    // Omit NULL columns on staged inserts so Postgres DEFAULT/SERIAL values apply.
                    if !val.is_null() {
                        insert_cols.push((
                            col.name.clone(),
                            TypedParam::from_cell(val, col.type_name.clone()),
                        ));
                    }
                }
            }
            mutations.push(StagedMutation::Insert {
                schema: tv.schema.clone(),
                table: tv.table.clone(),
                columns: insert_cols,
            });
        }

        // 3. Staged DELETEs.
        let mut del_rows: Vec<usize> = self.staged_edits.deleted_rows.iter().copied().collect();
        del_rows.sort_unstable();
        for row_ix in del_rows {
            let Some(predicates) = self.build_row_predicates(row_ix, cx) else {
                return Err(format!("Cannot identify row #{} for DELETE.", row_ix + 1));
            };
            mutations.push(StagedMutation::Delete {
                schema: tv.schema.clone(),
                table: tv.table.clone(),
                predicates,
            });
        }

        Ok(mutations)
    }

    fn preview_staged_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mutations = match self.build_staged_mutations(cx) {
            Ok(m) if !m.is_empty() => m,
            Ok(_) => return,
            Err(err) => {
                cx.emit(QueryTabEvent::Notify {
                    kind: ToastKind::Error,
                    title: "Preview Failed".into(),
                    message: err,
                });
                return;
            }
        };

        let Some(conn) = self.connection.as_ref() else {
            return;
        };
        let sql_preview = conn.preview_staged_mutations(&mutations);
        let sql_for_copy = sql_preview.clone();
        let count = mutations.len();

        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme();
            let copy_text = sql_for_copy.clone();
            dialog
                .title(format!("Preview Staged SQL ({count} statement(s))"))
                .w(px(640.))
                .child(
                    div()
                        .v_flex()
                        .gap_3()
                        .w_full()
                        .child(
                            Label::new(
                                "These statements will execute atomically inside a single transaction.",
                            )
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .id("staged-sql-preview-scroll")
                                .p_3()
                                .max_h(px(340.))
                                .overflow_y_scroll()
                                .rounded(px(6.))
                                .bg(theme.secondary)
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .child(sql_preview.clone()),
                        )
                        .child(
                            div()
                                .h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("staged-copy-sql")
                                        .secondary()
                                        .small()
                                        .icon(IconName::Copy)
                                        .label("Copy SQL")
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                        }),
                                )
                                .child(
                                    Button::new("staged-close-preview")
                                        .primary()
                                        .small()
                                        .label("Close")
                                        .on_click(|_, window, cx| {
                                            window.close_dialog(cx);
                                        }),
                                ),
                        ),
                )
        });
    }

    fn commit_staged_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.staged_edits.is_committing {
            return;
        }
        let Some(pg) = self.connection.clone() else {
            return;
        };
        if pg.config().read_only {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Committing edits is blocked on read-only connections.".into(),
            });
            return;
        }
        let mutations = match self.build_staged_mutations(cx) {
            Ok(m) if !m.is_empty() => m,
            Ok(_) => return,
            Err(err) => {
                cx.emit(QueryTabEvent::Notify {
                    kind: ToastKind::Error,
                    title: "Commit Failed".into(),
                    message: err,
                });
                return;
            }
        };

        self.staged_edits.is_committing = true;
        cx.notify();

        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_on_tokio(async move {
                pg.commit_staged_mutations(&mutations).await
            })
            .await;

            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |tab, cx| {
                    tab.staged_edits.is_committing = false;
                    match res {
                        Ok(count) => {
                            tab.staged_edits.clear();
                            tab.table_state.update(cx, |table, cx| {
                                table.delegate_mut().clear_staged_marks();
                                table.refresh(cx);
                            });
                            cx.emit(QueryTabEvent::Notify {
                                kind: ToastKind::Success,
                                title: "Changes Committed".into(),
                                message: format!(
                                    "Committed {count} statement(s) in a single transaction."
                                ),
                            });
                            tab.run_table_viewer_page(window, cx);
                        }
                        Err(err) => {
                            cx.emit(QueryTabEvent::Notify {
                                kind: ToastKind::Error,
                                title: "Commit Rolled Back".into(),
                                message: err,
                            });
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    fn start_inline_cell_edit(
        &mut self,
        vis_row: usize,
        vis_col: usize,
        actual_row: usize,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connection.as_ref().is_some_and(|c| c.config().read_only) {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Inline cell edits are blocked on read-only connections.".into(),
            });
            return;
        }
        // Stage any currently open inline editor before switching to another cell.
        self.commit_inline_cell_edit(None, false, window, cx);

        let initial_text = {
            let tbl = self.table_state.read(cx);
            tbl.delegate()
                .get_row(actual_row)
                .and_then(|r| r.get(col_ix))
                .map(|c| {
                    if c.is_null() {
                        String::new()
                    } else {
                        c.display_text()
                    }
                })
                .unwrap_or_default()
        };

        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial_text));
        input.update(cx, |s, cx| {
            s.focus(window, cx);
        });

        self.table_state.update(cx, |table, cx| {
            let del = table.delegate_mut();
            del.set_selection_rect((vis_row, vis_col), (vis_row, vis_col));
            del.set_inline_editor(Some(InlineCellEditor {
                actual_row,
                actual_col: col_ix,
                vis_row,
                vis_col,
                input,
            }));
            cx.notify();
        });
        cx.notify();
    }

    fn commit_inline_cell_edit(
        &mut self,
        advance: Option<(isize, isize)>,
        open_next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.table_state.update(cx, |table, cx| {
            let ed = table.delegate().inline_editor().cloned();
            if ed.is_some() {
                table.delegate_mut().set_inline_editor(None);
                cx.notify();
            }
            ed
        });
        let Some(ed) = active else {
            return;
        };

        let raw_text = ed.input.read(cx).value().to_string();
        let current_val = self
            .table_state
            .read(cx)
            .delegate()
            .get_row(ed.actual_row)
            .and_then(|r| r.get(ed.actual_col))
            .cloned()
            .unwrap_or(CellValue::Null);
        let original_text = if current_val.is_null() {
            String::new()
        } else {
            current_val.display_text()
        };
        if raw_text != original_text {
            let parsed = self.parse_cell_input(ed.actual_col, &raw_text, cx);
            if parsed != current_val {
                self.commit_cell_update(ed.actual_row, ed.actual_col, parsed, cx);
            }
        }

        if let Some((dr, dc)) = advance {
            let next_target = self.table_state.update(cx, |table, cx| {
                let del = table.delegate_mut();
                del.set_selection_rect((ed.vis_row, ed.vis_col), (ed.vis_row, ed.vis_col));
                del.move_selection(dr, dc, false);
                let next = del.selection_bounds().and_then(|((r, c), _)| {
                    del.resolve_visible_cell(r, c).map(|(ar, ac)| (r, c, ar, ac))
                });
                cx.notify();
                next
            });
            if open_next
                && let Some((vr, vc, ar, ac)) = next_target
            {
                self.start_inline_cell_edit(vr, vc, ar, ac, window, cx);
                return;
            }
        }
        window.focus(&self.grid_focus_handle, cx);
        cx.notify();
    }

    fn cancel_inline_cell_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().set_inline_editor(None);
            cx.notify();
        });
        window.focus(&self.grid_focus_handle, cx);
        cx.notify();
    }

    fn revert_single_cell(&mut self, actual_row: usize, col_ix: usize, cx: &mut Context<Self>) {
        let Some(orig_val) = self.staged_edits.original_cells.remove(&(actual_row, col_ix)) else {
            return;
        };
        self.staged_edits.edited_cells.remove(&(actual_row, col_ix));
        self.table_state.update(cx, |table, cx| {
            let del = table.delegate_mut();
            del.set_cell(actual_row, col_ix, orig_val);
            del.unmark_cell_dirty(actual_row, col_ix);
            table.refresh(cx);
        });
        cx.notify();
    }

    fn discard_staged_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_inline_cell_edit(window, cx);
        let base_count = self.staged_edits.base_row_count;
        let originals: Vec<((usize, usize), CellValue)> =
            self.staged_edits.original_cells.drain().collect();
        self.staged_edits.clear();

        self.table_state.update(cx, |table, cx| {
            let del = table.delegate_mut();
            for ((row_ix, col_ix), orig_val) in originals {
                del.set_cell(row_ix, col_ix, orig_val);
            }
            if let Some(base) = base_count {
                del.discard_staged_rows(base);
            } else {
                del.clear_staged_marks();
            }
            table.refresh(cx);
        });
        cx.emit(QueryTabEvent::Notify {
            kind: ToastKind::Info,
            title: "Changes Reverted".into(),
            message: "Reverted all uncommitted grid edits.".into(),
        });
        cx.notify();
    }

    fn commit_cell_update(
        &mut self,
        actual_row: usize,
        col_ix: usize,
        new_value: CellValue,
        cx: &mut Context<Self>,
    ) {
        // If not a Table Viewer tab, update locally in the grid (skipping no-ops).
        if self.table_viewer.is_none() {
            let unchanged = self
                .table_state
                .read(cx)
                .delegate()
                .get_row(actual_row)
                .and_then(|r| r.get(col_ix))
                .is_some_and(|v| *v == new_value);
            if unchanged {
                return;
            }
            self.table_state.update(cx, |table, cx| {
                table.delegate_mut().set_cell(actual_row, col_ix, new_value);
                table.refresh(cx);
            });
            cx.notify();
            return;
        }
        let Some(pg) = self.connection.clone() else {
            return;
        };
        if pg.config().read_only {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Inline cell edits are blocked on read-only connections.".into(),
            });
            return;
        }

        let is_staged_insert = self.staged_edits.inserted_rows.contains(&actual_row);
        let mut is_dirty_now = true;
        if !is_staged_insert {
            let current_val = self
                .table_state
                .read(cx)
                .delegate()
                .get_row(actual_row)
                .and_then(|r| r.get(col_ix))
                .cloned()
                .unwrap_or(CellValue::Null);
            let orig = self
                .staged_edits
                .original_cells
                .entry((actual_row, col_ix))
                .or_insert(current_val);
            if *orig == new_value {
                self.staged_edits.original_cells.remove(&(actual_row, col_ix));
                self.staged_edits.edited_cells.remove(&(actual_row, col_ix));
                is_dirty_now = false;
            } else {
                self.staged_edits
                    .edited_cells
                    .insert((actual_row, col_ix), new_value.clone());
            }
        }

        self.table_state.update(cx, |table, cx| {
            let del = table.delegate_mut();
            del.set_cell(actual_row, col_ix, new_value);
            if is_dirty_now {
                del.mark_cell_dirty(actual_row, col_ix);
            } else {
                del.unmark_cell_dirty(actual_row, col_ix);
            }
            table.refresh(cx);
        });
        cx.notify();
    }

    fn add_default_row(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.table_viewer.is_none() {
            return;
        }
        let Some(pg) = self.connection.clone() else {
            return;
        };
        if pg.config().read_only {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Inline cell edits are blocked on read-only connections.".into(),
            });
            return;
        }

        let col_count = self.table_state.read(cx).delegate().columns().len();
        if col_count == 0 {
            return;
        }
        let current_len = self.table_state.read(cx).delegate().row_count();
        self.staged_edits.base_row_count.get_or_insert(current_len);

        let new_row = vec![CellValue::Null; col_count];
        let mut inserted_idx = 0;
        self.table_state.update(cx, |table, cx| {
            inserted_idx = table.delegate_mut().push_staged_insert_row(new_row);
            table.refresh(cx);
        });
        self.staged_edits.inserted_rows.push(inserted_idx);
        cx.notify();
    }

    fn clone_row(&mut self, actual_row: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(tv) = &self.table_viewer else {
            return;
        };
        let Some(pg) = self.connection.clone() else {
            return;
        };
        if pg.config().read_only {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Inline cell edits are blocked on read-only connections.".into(),
            });
            return;
        }

        let cloned_cells = {
            let table = self.table_state.read(cx);
            let del = table.delegate();
            let Some(row) = del.get_row(actual_row) else {
                return;
            };
            del.columns()
                .iter()
                .zip(row.iter())
                .map(|(c, v)| {
                    if tv.pk_columns.len() == 1 && tv.pk_columns[0] == c.name {
                        CellValue::Null
                    } else {
                        v.clone()
                    }
                })
                .collect::<Vec<_>>()
        };
        if cloned_cells.is_empty() {
            return;
        }

        let current_len = self.table_state.read(cx).delegate().row_count();
        self.staged_edits.base_row_count.get_or_insert(current_len);
        let mut inserted_idx = 0;
        self.table_state.update(cx, |table, cx| {
            inserted_idx = table.delegate_mut().push_staged_insert_row(cloned_cells);
            table.refresh(cx);
        });
        self.staged_edits.inserted_rows.push(inserted_idx);
        cx.notify();
    }

    fn confirm_delete_row(
        &mut self,
        actual_row: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.table_viewer.is_none() {
            return;
        }
        let Some(pg) = self.connection.clone() else {
            return;
        };
        if pg.config().read_only {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Inline cell edits are blocked on read-only connections.".into(),
            });
            return;
        }

        // If deleting an uncommitted staged insert row, just mark it removed from inserted_rows.
        if let Some(pos) = self
            .staged_edits
            .inserted_rows
            .iter()
            .position(|&r| r == actual_row)
        {
            self.staged_edits.inserted_rows.remove(pos);
            self.table_state.update(cx, |table, cx| {
                table.delegate_mut().set_row_deleted(actual_row, true);
                table.refresh(cx);
            });
            cx.notify();
            return;
        }

        let now_deleted = if self.staged_edits.deleted_rows.contains(&actual_row) {
            self.staged_edits.deleted_rows.remove(&actual_row);
            false
        } else {
            self.staged_edits.deleted_rows.insert(actual_row);
            true
        };
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().set_row_deleted(actual_row, now_deleted);
            table.refresh(cx);
        });
        cx.notify();
    }

    pub fn run_table_viewer_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tv) = &self.table_viewer else {
            return;
        };
        let escaped_schema = tv.schema.replace('"', "\"\"");
        let escaped_table = tv.table.replace('"', "\"\"");
        let where_raw = tv.where_input.read(cx).value().trim().to_string();
        let order_raw = tv.order_input.read(cx).value().trim().to_string();
        let offset = tv.page.saturating_mul(tv.page_size);

        let mut sql = format!("SELECT * FROM \"{escaped_schema}\".\"{escaped_table}\"");
        if !where_raw.is_empty() {
            sql.push_str(&format!(" WHERE {where_raw}"));
        }
        if !order_raw.is_empty() {
            sql.push_str(&format!(" ORDER BY {order_raw}"));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {};", tv.page_size, offset));

        self.row_limit = tv.page_size;
        self.set_sql(sql.clone(), window, cx);
        self.execute_sql(sql, cx);
    }

    pub fn apply_settings(
        &mut self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.default_row_limit = settings.default_row_limit;
        self.editor_state.update(cx, |state, cx| {
            state.set_line_number(settings.editor_line_numbers, window, cx);
            state.set_soft_wrap(settings.editor_soft_wrap, window, cx);
        });
        cx.notify();
    }

    pub fn set_connection(
        &mut self,
        conn_id: Option<Uuid>,
        conn_name: Option<String>,
        database: Option<String>,
        conn: Option<Arc<dyn DbConnection>>,
        cx: &mut Context<Self>,
    ) {
        self.connection_id = conn_id;
        let db = database.or_else(|| conn.as_ref().map(|c| c.database_name().to_string()));
        if let Ok(mut guard) = self.shared_completion_target.write() {
            *guard = conn_id.zip(db.clone());
        }
        self.connection_name = conn_name;
        self.database_name = db;
        self.connection = conn;
        cx.notify();
    }

    pub fn set_sql(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_state
            .update(cx, |state, cx| state.set_value(sql, window, cx));
    }

    /// Execute selection, statement at cursor, or full SQL buffer.
    pub fn run_smart(&mut self, cx: &mut Context<Self>) {
        let (full_sql, selected, cursor_byte) = {
            let ed = self.editor_state.read(cx);
            let full = ed.value().to_string();
            let sel = ed.selected_text().to_string();
            let sel_opt = if sel.trim().is_empty() {
                None
            } else {
                Some(sel)
            };
            (full, sel_opt, ed.cursor())
        };

        let Some(sql) = extract_executable_sql(&full_sql, selected.as_deref(), cursor_byte) else {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Info,
                title: "Nothing to Run".into(),
                message: "Write a SQL statement first.".into(),
            });
            return;
        };

        self.row_limit = self.default_row_limit;
        self.execute_sql(sql, cx);
    }

    /// Format the current SQL buffer with readable multi-line clause layout.
    pub fn format_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.editor_state.read(cx).value().to_string();
        if raw.trim().is_empty() {
            return;
        }
        let formatted = format_sql_text(&raw);
        self.editor_state
            .update(cx, |state, cx| state.set_value(formatted, window, cx));
        cx.notify();
    }

    /// Run `EXPLAIN (FORMAT JSON)` or `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` on the current statement.
    pub fn run_explain(&mut self, analyze: bool, cx: &mut Context<Self>) {
        let Some(pg) = self.connection.clone() else {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Not Connected".into(),
                message: "Select a connected database in the sidebar first.".into(),
            });
            return;
        };

        let (full_sql, selected, cursor_byte) = {
            let ed = self.editor_state.read(cx);
            let full = ed.value().to_string();
            let sel = ed.selected_text().to_string();
            let sel_opt = if sel.trim().is_empty() {
                None
            } else {
                Some(sel)
            };
            (full, sel_opt, ed.cursor())
        };

        let Some(sql) = extract_executable_sql(&full_sql, selected.as_deref(), cursor_byte) else {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Info,
                title: "Nothing to Explain".into(),
                message: "Write a SQL statement first.".into(),
            });
            return;
        };
        if analyze && pg.config().read_only && !is_read_only_sql(&sql) {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "EXPLAIN ANALYZE executes the statement and is blocked for writes on read-only connections. Use EXPLAIN instead.".into(),
            });
            return;
        }

        self.is_running = true;
        self.error_message = None;
        self.explain_is_analyze = analyze;
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let res = runtime::run_on_tokio(async move { pg.explain_query(&sql, analyze).await })
                .await;

            let _ = this.update(cx, |tab, cx| {
                tab.is_running = false;
                match res {
                    Ok(plan) => {
                        tab.explain_plan = Some(plan);
                        tab.active_result_view = ResultViewMode::Plan;
                        tab.error_message = None;
                    }
                    Err(err) => {
                        tab.error_message = Some(err.to_string());
                        tab.active_result_view = ResultViewMode::Grid;
                    }
                }
                cx.notify();
            });
        });
        self.running_task = Some(task);
    }

    /// Execute an explicit transaction control command (`BEGIN`, `COMMIT`, `ROLLBACK`).
    pub fn run_tx_command(&mut self, cmd: &'static str, cx: &mut Context<Self>) {
        let Some(pg) = self.connection.clone() else {
            return;
        };
        if self.is_running {
            return;
        }
        self.is_running = true;
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let res = runtime::run_on_tokio(async move {
                pg.execute_batch(cmd).await.map_err(|e| e.to_string())
            })
            .await;

            let _ = this.update(cx, |tab, cx| {
                tab.is_running = false;
                match res {
                    Ok(()) => {
                        tab.tx_state = match cmd {
                            "BEGIN" => TxState::InTransaction,
                            "COMMIT" | "ROLLBACK" => TxState::Idle,
                            _ => tab.tx_state,
                        };
                        tab.error_message = None;
                        cx.emit(QueryTabEvent::Notify {
                            kind: ToastKind::Info,
                            title: format!("Transaction: {cmd}"),
                            message: format!("Executed {cmd} successfully."),
                        });
                    }
                    Err(err) => {
                        if tab.tx_state == TxState::InTransaction {
                            tab.tx_state = TxState::Aborted;
                        }
                        tab.error_message = Some(err.clone());
                        cx.emit(QueryTabEvent::Notify {
                            kind: ToastKind::Error,
                            title: format!("{cmd} Failed"),
                            message: err,
                        });
                    }
                }
                cx.notify();
            });
        });
        self.running_task = Some(task);
    }

    fn select_result_set(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(snap) = self.result_sets.get(ix).cloned() else {
            return;
        };
        self.active_result_set = ix;
        self.active_result_view = ResultViewMode::Grid;
        self.summary = Some(snap.summary);
        self.table_state.update(cx, |table, cx| {
            let d = table.delegate_mut();
            d.clear();
            d.set_columns(snap.columns);
            d.append_rows(snap.rows);
            table.refresh(cx);
        });
        cx.notify();
    }

    /// Execute the entire SQL buffer (supports multiple statements -> multiple result sets).
    pub fn run_all(&mut self, cx: &mut Context<Self>) {
        let full_sql = self.editor_state.read(cx).value().trim().to_string();
        if full_sql.is_empty() {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Info,
                title: "Nothing to Run".into(),
                message: "Write a SQL statement first.".into(),
            });
            return;
        }
        self.row_limit = self.default_row_limit;
        let statements: Vec<String> = split_statements(&full_sql)
            .into_iter()
            .map(|s| s.text)
            .collect();
        if statements.len() <= 1 {
            self.execute_sql(full_sql, cx);
        } else {
            self.execute_multi_sql(statements, cx);
        }
    }

    fn execute_multi_sql(&mut self, statements: Vec<String>, cx: &mut Context<Self>) {
        let Some(pg) = self.connection.clone() else {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Not Connected".into(),
                message: "Select a connected database in the sidebar first.".into(),
            });
            return;
        };
        for stmt in &statements {
            if pg.config().read_only && !is_read_only_sql(stmt) {
                cx.emit(QueryTabEvent::Notify {
                    kind: ToastKind::Error,
                    title: "Read-Only Connection".into(),
                    message: "Only read-only queries are allowed on this connection.".into(),
                });
                return;
            }
            if let Some(reason) = find_unsafe_mutation_without_where(stmt) {
                cx.emit(QueryTabEvent::ConfirmUnsafeQuery {
                    reason: reason.to_string(),
                    sql: stmt.clone(),
                });
                return;
            }
        }

        let conn_id = self.connection_id.unwrap_or_else(Uuid::nil);
        let conn_name = self
            .connection_name
            .clone()
            .unwrap_or_else(|| pg.config().name.clone());
        let row_limit = self.row_limit;
        let need_auto_begin = !self.auto_commit && self.tx_state == TxState::Idle;

        self.staged_edits.clear();
        self.is_running = true;
        self.error_message = None;
        self.summary = None;
        self.result_sets.clear();
        self.active_result_set = 0;
        self.active_result_view = ResultViewMode::Grid;
        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().clear();
            table.refresh(cx);
        });
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let mut snapshots: Vec<ResultSetSnapshot> = Vec::new();
            let mut first_error: Option<String> = None;
            let mut tx_began = false;

            if need_auto_begin {
                let pg_b = pg.clone();
                if runtime::run_on_tokio(async move { pg_b.execute_batch("BEGIN").await })
                    .await
                    .is_ok()
                {
                    tx_began = true;
                }
            }

            for (idx, stmt) in statements.iter().enumerate() {
                let pg_s = pg.clone();
                let stmt_exec = stmt.clone();
                let Ok(mut rx) = runtime::try_run_on_tokio(async move {
                    pg_s.execute_streaming(stmt_exec, row_limit)
                })
                .await
                else {
                    first_error = Some("Background query task terminated unexpectedly.".into());
                    break;
                };

                let mut cols: Vec<ColumnInfo> = Vec::new();
                let mut rows: Vec<Vec<CellValue>> = Vec::new();
                let mut completed: Option<QuerySummary> = None;

                while let Some(ev) = rx.recv().await {
                    match ev {
                        QueryEvent::Columns(c) => cols = c,
                        QueryEvent::Rows(batch) => rows.extend(batch),
                        QueryEvent::Completed(sum) => {
                            completed = Some(sum);
                            break;
                        }
                        QueryEvent::Error(err) => {
                            first_error = Some(format!("Statement {}: {err}", idx + 1));
                            break;
                        }
                    }
                }

                if first_error.is_some() {
                    break;
                }

                if let Some(sum) = completed {
                    snapshots.push(ResultSetSnapshot {
                        label: format!("Result {}", idx + 1),
                        columns: cols,
                        rows,
                        summary: sum,
                    });
                }
            }

            let joined_sql = statements.join(";\n");
            let _ = this.update(cx, |tab, cx| {
                tab.is_running = false;
                if tx_began {
                    tab.tx_state = TxState::InTransaction;
                }
                if let Some(err) = first_error {
                    if tab.tx_state == TxState::InTransaction {
                        tab.tx_state = TxState::Aborted;
                    }
                    tab.error_message = Some(err.clone());
                    cx.emit(QueryTabEvent::QueryFinished {
                        connection_id: conn_id,
                        connection_name: conn_name.clone(),
                        sql: joined_sql,
                        duration_ms: 0,
                        status: "error".into(),
                        row_count: None,
                        error_message: Some(err),
                    });
                } else {
                    let total_ms: i64 = snapshots
                        .iter()
                        .map(|s| s.summary.duration.as_millis() as i64)
                        .sum();
                    tab.result_sets = snapshots;
                    if !tab.result_sets.is_empty() {
                        tab.select_result_set(0, cx);
                    }
                    cx.emit(QueryTabEvent::QueryFinished {
                        connection_id: conn_id,
                        connection_name: conn_name.clone(),
                        sql: joined_sql,
                        duration_ms: total_ms,
                        status: "ok".into(),
                        row_count: Some(tab.result_sets.len() as i64),
                        error_message: None,
                    });
                }
                cx.notify();
            });
        });

        self.running_task = Some(task);
    }

    /// Re-run the last query with a larger row limit (Load More).
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(sql) = self.last_executed_sql.clone() else {
            return;
        };
        self.row_limit = self.row_limit.saturating_add(self.default_row_limit);
        self.execute_sql(sql, cx);
    }

    pub fn execute_sql(&mut self, sql: String, cx: &mut Context<Self>) {
        let Some(pg) = self.connection.clone() else {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Not Connected".into(),
                message: "Select a connected database in the sidebar first.".into(),
            });
            return;
        };
        if pg.config().read_only && !is_read_only_sql(&sql) {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Only read-only queries (SELECT, EXPLAIN, SHOW) are allowed on this connection.".into(),
            });
            return;
        }
        if let Some(reason) = find_unsafe_mutation_without_where(&sql) {
            cx.emit(QueryTabEvent::ConfirmUnsafeQuery {
                reason: reason.to_string(),
                sql,
            });
            return;
        }
        self.execute_sql_confirmed(sql, cx);
    }

    /// Execute SQL after any safety prompt has been confirmed (still enforces read-only mode).
    pub fn execute_sql_confirmed(&mut self, sql: String, cx: &mut Context<Self>) {
        let Some(pg) = self.connection.clone() else {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Not Connected".into(),
                message: "Select a connected database in the sidebar first.".into(),
            });
            return;
        };
        if pg.config().read_only && !is_read_only_sql(&sql) {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Writes and DDL are blocked on read-only connections.".into(),
            });
            return;
        }
        let conn_id = self.connection_id.unwrap_or_else(Uuid::nil);
        let conn_name = self
            .connection_name
            .clone()
            .unwrap_or_else(|| pg.config().name.clone());

        self.staged_edits.clear();
        self.is_running = true;
        self.error_message = None;
        self.summary = None;
        self.result_sets.clear();
        self.active_result_set = 0;
        self.active_result_view = ResultViewMode::Grid;
        self.last_executed_sql = Some(sql.clone());
        let row_limit = self.row_limit;
        let need_auto_begin = !self.auto_commit && self.tx_state == TxState::Idle;
        let upper_trimmed = sql.trim().to_ascii_uppercase();
        let is_explicit_tx_stmt = upper_trimmed.starts_with("BEGIN")
            || upper_trimmed.starts_with("START TRANSACTION")
            || upper_trimmed.starts_with("COMMIT")
            || upper_trimmed.starts_with("ROLLBACK");

        self.table_state.update(cx, |table, cx| {
            table.delegate_mut().clear();
            table.refresh(cx);
        });
        cx.notify();

        let sql_for_exec = sql.clone();
        let sql_for_history = sql;

        let task = cx.spawn(async move |this, cx| {
            if need_auto_begin && !is_explicit_tx_stmt {
                let pg_b = pg.clone();
                if runtime::run_on_tokio(async move { pg_b.execute_batch("BEGIN").await })
                    .await
                    .is_ok()
                {
                    let _ = this.update(cx, |tab, _| {
                        tab.tx_state = TxState::InTransaction;
                    });
                }
            }

            let Ok(mut rx) = runtime::try_run_on_tokio(async move {
                pg.execute_streaming(sql_for_exec, row_limit)
            })
            .await
            else {
                let _ = this.update(cx, |tab, cx| {
                    tab.is_running = false;
                    cx.emit(QueryTabEvent::Notify {
                        kind: ToastKind::Error,
                        title: "Query Failed".into(),
                        message: "Background query task terminated unexpectedly.".into(),
                    });
                    cx.notify();
                });
                return;
            };

            while let Some(event) = rx.recv().await {
                let stop = this
                    .update(cx, |tab, cx| match event {
                        QueryEvent::Columns(cols) => {
                            tab.table_state.update(cx, |table, cx| {
                                table.delegate_mut().set_columns(cols);
                                table.refresh(cx);
                            });
                            cx.notify();
                            false
                        }
                        QueryEvent::Rows(batch) => {
                            tab.table_state.update(cx, |table, cx| {
                                table.delegate_mut().append_rows(batch);
                                table.refresh(cx);
                            });
                            cx.notify();
                            false
                        }
                        QueryEvent::Completed(summary) => {
                            tab.is_running = false;
                            if upper_trimmed.starts_with("BEGIN")
                                || upper_trimmed.starts_with("START TRANSACTION")
                            {
                                tab.tx_state = TxState::InTransaction;
                            } else if upper_trimmed.starts_with("COMMIT")
                                || upper_trimmed.starts_with("ROLLBACK")
                            {
                                tab.tx_state = TxState::Idle;
                            }
                            let duration_ms = summary.duration.as_millis() as i64;
                            let row_count = Some(
                                summary
                                    .rows_affected
                                    .map(|n| n as i64)
                                    .unwrap_or(summary.rows_loaded as i64),
                            );
                            tab.summary = Some(summary);
                            cx.emit(QueryTabEvent::QueryFinished {
                                connection_id: conn_id,
                                connection_name: conn_name.clone(),
                                sql: sql_for_history.clone(),
                                duration_ms,
                                status: "ok".into(),
                                row_count,
                                error_message: None,
                            });
                            cx.notify();
                            true
                        }
                        QueryEvent::Error(err) => {
                            tab.is_running = false;
                            if tab.tx_state == TxState::InTransaction {
                                tab.tx_state = TxState::Aborted;
                            }
                            tab.error_message = Some(err.clone());
                            cx.emit(QueryTabEvent::QueryFinished {
                                connection_id: conn_id,
                                connection_name: conn_name.clone(),
                                sql: sql_for_history.clone(),
                                duration_ms: 0,
                                status: "error".into(),
                                row_count: None,
                                error_message: Some(err),
                            });
                            cx.notify();
                            true
                        }
                    })
                    .unwrap_or(true);

                if stop {
                    break;
                }
            }

            let _ = this.update(cx, |tab, cx| {
                if tab.is_running {
                    tab.is_running = false;
                    cx.notify();
                }
            });
        });

        self.running_task = Some(task);
    }

    /// Truly cancel the running query on the PostgreSQL server via its CancelToken.
    pub fn cancel_query(&mut self, cx: &mut Context<Self>) {
        if !self.is_running {
            return;
        }
        let Some(pg) = self.connection.clone() else {
            return;
        };

        cx.spawn(async move |this, cx| {
            let res = runtime::run_on_tokio(async move { pg.cancel_query().await }).await;
            let _ = this.update(cx, |_tab, cx| {
                if let Err(err) = res {
                    cx.emit(QueryTabEvent::Notify {
                        kind: ToastKind::Error,
                        title: "Cancel Failed".into(),
                        message: err.to_string(),
                    });
                } else {
                    cx.emit(QueryTabEvent::Notify {
                        kind: ToastKind::Info,
                        title: "Query Cancelled".into(),
                        message: "Sent cancel request to the database.".into(),
                    });
                }
            });
        })
        .detach();
    }

    fn render_toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let has_conn = self.connection.is_some();
        let caps = self.connection.as_ref().map(|c| c.capabilities());
        let supports_explain = caps.as_ref().is_none_or(|c| c.supports_explain);
        let supports_analyze = caps.as_ref().is_none_or(|c| c.supports_explain_analyze());
        let supports_tx = caps.as_ref().is_some_and(|c| c.supports_transactions);
        let supports_cancel = caps.as_ref().is_some_and(|c| c.supports_cancel);
        let has_rows = self.table_state.read(cx).delegate().row_count() > 0;
        let has_more = self.summary.as_ref().is_some_and(|s| s.has_more);

        let tab_id = self.id;
        div()
            .h_flex()
            .h(px(36.))
            .px_3()
            .gap_2()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new(format!("run-smart-{tab_id}"))
                            .primary()
                            .xsmall()
                            .disabled(self.is_running || !has_conn)
                            .icon(IconName::Play)
                            .label(if self.is_running { "Running…" } else { "Run (Ctrl+Enter)" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_smart(cx);
                            })),
                    )
                    .child(
                        Button::new(format!("run-all-{tab_id}"))
                            .secondary()
                            .xsmall()
                            .disabled(self.is_running || !has_conn)
                            .icon(IconName::ListVideo)
                            .label("Run All")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_all(cx);
                            })),
                    )
                    .when(supports_explain, |el| {
                        el.child(
                            Button::new(format!("explain-{tab_id}"))
                                .ghost()
                                .xsmall()
                                .disabled(self.is_running || !has_conn)
                                .label("Explain")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_explain(false, cx);
                                })),
                        )
                    })
                    .when(supports_analyze, |el| {
                        el.child(
                            Button::new(format!("explain-analyze-{tab_id}"))
                                .ghost()
                                .xsmall()
                                .disabled(self.is_running || !has_conn)
                                .label("Analyze")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_explain(true, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(format!("format-sql-{tab_id}"))
                            .ghost()
                            .xsmall()
                            .label("Format")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.format_sql(window, cx);
                            })),
                    )
                    .child(
                        Button::new(format!("save-sql-{tab_id}"))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Bookmark)
                            .label("Save")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let sql = this.editor_state.read(cx).value().to_string();
                                cx.emit(QueryTabEvent::SaveQueryRequested {
                                    default_name: this.title.clone(),
                                    sql,
                                });
                            })),
                    )
                    // Transaction controls (capability-gated)
                    .when(has_conn && supports_tx, |el| {
                        let auto_commit = self.auto_commit;
                        let tx_state = self.tx_state;
                        el.child(
                            Button::new(format!("tx-autocommit-{tab_id}"))
                                .xsmall()
                                .when(auto_commit, |b| b.ghost())
                                .when(!auto_commit, |b| b.secondary())
                                .label(if auto_commit {
                                    "Auto-commit"
                                } else {
                                    "Manual TX"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.auto_commit = !this.auto_commit;
                                    cx.notify();
                                })),
                        )
                        .when(!auto_commit && tx_state == TxState::Idle, |el| {
                            el.child(
                                Button::new(format!("tx-begin-{tab_id}"))
                                    .secondary()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .label("BEGIN")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_tx_command("BEGIN", cx);
                                    })),
                            )
                        })
                        .when(tx_state != TxState::Idle, |el| {
                            let (badge, color) = match tx_state {
                                TxState::InTransaction => ("IN TX", theme.warning),
                                TxState::Aborted => ("TX ABORTED", theme.danger),
                                TxState::Idle => ("IDLE", theme.muted_foreground),
                            };
                            el.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(4.))
                                    .bg(color.opacity(0.18))
                                    .text_size(px(10.))
                                    .font_semibold()
                                    .text_color(color)
                                    .child(badge),
                            )
                            .when(tx_state == TxState::InTransaction, |el| {
                                el.child(
                                    Button::new(format!("tx-commit-{tab_id}"))
                                        .primary()
                                        .xsmall()
                                        .disabled(self.is_running)
                                        .label("COMMIT")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_tx_command("COMMIT", cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new(format!("tx-rollback-{tab_id}"))
                                    .danger()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .label("ROLLBACK")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_tx_command("ROLLBACK", cx);
                                    })),
                            )
                        })
                    })
                    .when(self.is_running && supports_cancel, |el| {
                        el.child(
                            Button::new(format!("cancel-query-{tab_id}"))
                                .danger()
                                .xsmall()
                                .icon(IconName::Square)
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_query(cx);
                                })),
                        )
                    })
                    .when(has_more && !self.is_running, |el| {
                        el.child(
                            Button::new(format!("load-more-{tab_id}"))
                                .secondary()
                                .xsmall()
                                .icon(IconName::Download)
                                .label(format!("Load More (+{DEFAULT_ROW_LIMIT})"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.load_more(cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .when(has_rows, |el| {
                        el.child(
                            Button::new(format!("export-csv-{tab_id}"))
                                .ghost()
                                .xsmall()
                                .icon(IconName::FileSpreadsheet)
                                .label("CSV")
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(QueryTabEvent::ExportRequested {
                                        format: ExportFormat::Csv,
                                    });
                                })),
                        )
                        .child(
                            Button::new(format!("export-json-{tab_id}"))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Braces)
                                .label("JSON")
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(QueryTabEvent::ExportRequested {
                                        format: ExportFormat::Json,
                                    });
                                })),
                        )
                    })
                    .child(
                        div()
                            .h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Icon::new(IconName::Database)
                                    .size_3p5()
                                    .text_color(if has_conn {
                                        theme.success
                                    } else {
                                        theme.muted_foreground
                                    }),
                            )
                            .child(
                                Label::new(match (&self.connection_name, &self.database_name) {
                                    (Some(srv), Some(db)) => format!("{srv} / {db}"),
                                    (Some(srv), None) => srv.clone(),
                                    _ => "Not connected".into(),
                                })
                                .text_xs()
                                .text_color(if has_conn {
                                    theme.success
                                } else {
                                    theme.muted_foreground
                                }),
                            ),
                    ),
            )
    }

    fn fit_all_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.table_state.update(cx, |table, cx| {
            let count = table.delegate().visible_column_count();
            for vis_ix in 0..count {
                table.fit_col(vis_ix, window, cx);
            }
        });
    }

    fn copy_selected_cells(&mut self, cx: &mut Context<Self>) {
        let copied = self
            .table_state
            .read(cx)
            .delegate()
            .selected_range_as_tsv();
        let Some((text, rows, cols)) = copied else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let msg = if rows == 1 && cols == 1 {
            "Copied 1 cell to clipboard.".to_string()
        } else {
            format!("Copied {rows}×{cols} cells (TSV) to clipboard.")
        };
        cx.emit(QueryTabEvent::Notify {
            kind: ToastKind::Success,
            title: "Copied".into(),
            message: msg,
        });
    }

    fn paste_clipboard_into_selection(&mut self, cx: &mut Context<Self>) {
        if self.connection.as_ref().is_some_and(|c| c.config().read_only) {
            cx.emit(QueryTabEvent::Notify {
                kind: ToastKind::Error,
                title: "Read-Only Connection".into(),
                message: "Pasting edits is blocked on read-only connections.".into(),
            });
            return;
        }
        let Some(raw_clip) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if raw_clip.is_empty() {
            return;
        }
        let grid = parse_clipboard_grid(&raw_clip);
        if grid.is_empty() {
            return;
        }

        let Some(((r0, c0), (r1, c1))) = self
            .table_state
            .read(cx)
            .delegate()
            .selection_bounds()
        else {
            return;
        };

        let is_single_val = grid.len() == 1 && grid[0].len() == 1;
        let mut updates: Vec<(usize, usize, String)> = Vec::new();
        let mut max_pasted_r = r0;
        let mut max_pasted_c = c0;

        {
            let tbl = self.table_state.read(cx);
            let del = tbl.delegate();
            if is_single_val {
                let val = &grid[0][0];
                for vr in r0..=r1 {
                    for vc in c0..=c1 {
                        if let Some((ar, ac)) = del.resolve_visible_cell(vr, vc) {
                            updates.push((ar, ac, val.clone()));
                            max_pasted_r = max_pasted_r.max(vr);
                            max_pasted_c = max_pasted_c.max(vc);
                        }
                    }
                }
            } else {
                for (dr, row_vals) in grid.iter().enumerate() {
                    for (dc, val) in row_vals.iter().enumerate() {
                        let vr = r0 + dr;
                        let vc = c0 + dc;
                        if let Some((ar, ac)) = del.resolve_visible_cell(vr, vc) {
                            updates.push((ar, ac, val.clone()));
                            max_pasted_r = max_pasted_r.max(vr);
                            max_pasted_c = max_pasted_c.max(vc);
                        }
                    }
                }
            }
        }

        if updates.is_empty() {
            return;
        }
        let pasted_count = updates.len();
        for (actual_row, actual_col, raw_val) in updates {
            let parsed = self.parse_cell_input(actual_col, &raw_val, cx);
            self.commit_cell_update(actual_row, actual_col, parsed, cx);
        }
        self.table_state.update(cx, |table, cx| {
            table
                .delegate_mut()
                .set_selection_rect((r0, c0), (max_pasted_r, max_pasted_c));
            cx.notify();
        });
        cx.emit(QueryTabEvent::Notify {
            kind: ToastKind::Success,
            title: "Pasted".into(),
            message: format!("Pasted {pasted_count} cell(s)."),
        });
    }

    fn handle_grid_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.table_state.read(cx).delegate().inline_editor().is_some() {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let primary_mod = ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform;
        let shift = ev.keystroke.modifiers.shift;

        if primary_mod {
            match key {
                "c" => {
                    self.copy_selected_cells(cx);
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    self.paste_clipboard_into_selection(cx);
                    cx.stop_propagation();
                    return;
                }
                "a" => {
                    self.table_state.update(cx, |t, cx| {
                        t.delegate_mut().select_all();
                        cx.notify();
                    });
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        match key {
            "enter" | "f2" => {
                let target = {
                    let tbl = self.table_state.read(cx);
                    let del = tbl.delegate();
                    del.selection_bounds().and_then(|((r, c), _)| {
                        del.resolve_visible_cell(r, c).map(|(ar, ac)| (r, c, ar, ac))
                    })
                };
                if let Some((vr, vc, ar, ac)) = target {
                    self.start_inline_cell_edit(vr, vc, ar, ac, window, cx);
                    cx.stop_propagation();
                }
            }
            "up" => {
                self.table_state.update(cx, |t, cx| {
                    t.delegate_mut().move_selection(-1, 0, shift);
                    cx.notify();
                });
                cx.notify();
                cx.stop_propagation();
            }
            "down" => {
                self.table_state.update(cx, |t, cx| {
                    t.delegate_mut().move_selection(1, 0, shift);
                    cx.notify();
                });
                cx.notify();
                cx.stop_propagation();
            }
            "left" => {
                self.table_state.update(cx, |t, cx| {
                    t.delegate_mut().move_selection(0, -1, shift);
                    cx.notify();
                });
                cx.notify();
                cx.stop_propagation();
            }
            "right" => {
                self.table_state.update(cx, |t, cx| {
                    t.delegate_mut().move_selection(0, 1, shift);
                    cx.notify();
                });
                cx.notify();
                cx.stop_propagation();
            }
            "escape" => {
                self.table_state.update(cx, |t, cx| {
                    t.delegate_mut().clear_selection();
                    cx.notify();
                });
                cx.notify();
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn copy_results_as(&mut self, format: CopyResultsFormat, cx: &mut Context<Self>) {
        let (text, row_count, label) = {
            let tbl = self.table_state.read(cx);
            let d = tbl.delegate();
            let count = d.row_count();
            let (text, label) = match format {
                CopyResultsFormat::Csv => (d.all_rows_as_csv(), "CSV"),
                CopyResultsFormat::Json => (d.all_rows_as_json(), "JSON"),
                CopyResultsFormat::Tsv => (d.all_rows_as_tsv(), "TSV"),
                CopyResultsFormat::SqlInsert => (d.all_rows_as_sql_inserts(), "SQL INSERT"),
            };
            (text, count, label)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.emit(QueryTabEvent::Notify {
            kind: ToastKind::Success,
            title: format!("Copied as {label}"),
            message: format!("Copied {row_count} row(s) to clipboard."),
        });
    }

    fn render_results_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let tab_id = self.id;
        let (row_count, col_count, visible_col_count, sel_dims, col_items) = {
            let tbl = self.table_state.read(cx);
            let d = tbl.delegate();
            let items: Vec<(usize, String, String, bool)> = d
                .columns()
                .iter()
                .enumerate()
                .map(|(ix, c)| {
                    (
                        ix,
                        c.name.clone(),
                        c.type_name.clone(),
                        d.is_column_visible(ix),
                    )
                })
                .collect();
            (
                d.row_count(),
                d.columns().len(),
                d.visible_column_count(),
                d.selection_dimensions().filter(|(r, c)| *r * *c > 1),
                items,
            )
        };
        let has_plan = self.explain_plan.is_some();
        let show_plan = self.active_result_view == ResultViewMode::Plan && has_plan;

        let summary_text = if self.is_running {
            format!("Streaming rows… ({row_count} loaded)")
        } else if show_plan {
            if self.explain_is_analyze {
                "EXPLAIN ANALYZE Plan".into()
            } else {
                "EXPLAIN Plan".into()
            }
        } else if let Some(sum) = &self.summary {
            let dur = format_duration(sum.duration);
            if let Some(tag) = &sum.command_tag {
                format!("{tag} · {dur}")
            } else if sum.has_more {
                format!("{row_count} rows loaded (limit reached — click Load More) · {dur}")
            } else {
                format!("{row_count} row(s) · {dur}")
            }
        } else {
            "Results".into()
        };

        div()
            .v_flex()
            .size_full()
            .bg(theme.background)
            .child(
                div()
                    .h_flex()
                    .h(px(30.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        div()
                            .h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Icon::new(IconName::Table2)
                                    .size_3p5()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(Label::new(summary_text).text_xs().font_medium())
                            .when_some(sel_dims, |el, (r, c)| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(4.))
                                        .bg(theme.info.opacity(0.18))
                                        .text_size(px(10.))
                                        .font_medium()
                                        .text_color(theme.info)
                                        .child(format!("{r}×{c} selected")),
                                )
                            })
                            .when(self.result_sets.len() > 1, |el| {
                                el.child(
                                    div().h_flex().gap_1().ml_2().children(
                                        self.result_sets.iter().enumerate().map(|(ix, snap)| {
                                            let active = self.active_result_view
                                                == ResultViewMode::Grid
                                                && self.active_result_set == ix;
                                            let btn = Button::new(format!("rs-{tab_id}-{ix}"))
                                                .xsmall()
                                                .label(snap.label.clone());
                                            let btn = if active {
                                                btn.primary()
                                            } else {
                                                btn.ghost()
                                            };
                                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                                this.select_result_set(ix, cx);
                                            }))
                                        }),
                                    ),
                                )
                            })
                            .when(has_plan, |el| {
                                el.child(
                                    div()
                                        .h_flex()
                                        .gap_1()
                                        .ml_2()
                                        .child(
                                            Button::new(format!("view-grid-{tab_id}"))
                                                .xsmall()
                                                .when(!show_plan, |b| b.primary())
                                                .when(show_plan, |b| b.ghost())
                                                .label("Grid")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.active_result_view = ResultViewMode::Grid;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new(format!("view-plan-{tab_id}"))
                                                .xsmall()
                                                .when(show_plan, |b| b.primary())
                                                .when(!show_plan, |b| b.ghost())
                                                .label("Execution Plan")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.active_result_view = ResultViewMode::Plan;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            }),
                    )
                    .child(if show_plan {
                        Label::new("Yellow: Seq Scan · Red: Row estimate off ≥10×")
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .into_any_element()
                    } else if col_count > 0 {
                        let tab_weak_cols = cx.entity().downgrade();
                        let tab_weak_copy = cx.entity().downgrade();
                        let tab_weak_export = cx.entity().downgrade();
                        let any_hidden = visible_col_count < col_count;

                        div()
                            .h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Button::new(format!("fit-cols-{tab_id}"))
                                    .secondary()
                                    .xsmall()
                                    .icon(IconName::Columns3)
                                    .label("Fit columns")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.fit_all_columns(window, cx);
                                    })),
                            )
                            .child(
                                Button::new(format!("cols-picker-{tab_id}"))
                                    .secondary()
                                    .xsmall()
                                    .icon(IconName::Columns2)
                                    .label(format!("Columns ({visible_col_count}/{col_count})"))
                                    .dropdown_menu(move |mut menu, _, _| {
                                        let tab_all = tab_weak_cols.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new("Show All Columns")
                                                .disabled(!any_hidden)
                                                .on_click(move |_, _, cx| {
                                                    if let Some(tab) = tab_all.upgrade() {
                                                        tab.update(cx, |this, cx| {
                                                            this.table_state.update(cx, |t, cx| {
                                                                t.delegate_mut().show_all_columns();
                                                                t.refresh(cx);
                                                            });
                                                            cx.notify();
                                                        });
                                                    }
                                                }),
                                        )
                                        .separator();

                                        for (ix, name, ty, is_vis) in &col_items {
                                            let col_ix = *ix;
                                            let checked = *is_vis;
                                            let label = if ty.is_empty() {
                                                name.clone()
                                            } else {
                                                format!("{name}  ({ty})")
                                            };
                                            let tab_toggle = tab_weak_cols.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(label)
                                                    .checked(checked)
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(tab) = tab_toggle.upgrade() {
                                                            tab.update(cx, |this, cx| {
                                                                this.table_state.update(
                                                                    cx,
                                                                    |t, cx| {
                                                                        t.delegate_mut()
                                                                            .toggle_column_visibility(
                                                                                col_ix,
                                                                            );
                                                                        t.refresh(cx);
                                                                    },
                                                                );
                                                                cx.notify();
                                                            });
                                                        }
                                                    }),
                                            );
                                        }
                                        menu
                                    }),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .child(
                                        Button::new(format!("copy-csv-{tab_id}"))
                                            .secondary()
                                            .xsmall()
                                            .icon(IconName::Copy)
                                            .label("Copy as CSV")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.copy_results_as(CopyResultsFormat::Csv, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(format!("copy-more-{tab_id}"))
                                            .secondary()
                                            .xsmall()
                                            .icon(IconName::ChevronDown)
                                            .dropdown_menu(move |menu, _, _| {
                                                let t_csv = tab_weak_copy.clone();
                                                let t_json = tab_weak_copy.clone();
                                                let t_tsv = tab_weak_copy.clone();
                                                let t_sql = tab_weak_copy.clone();
                                                menu.item(
                                                    PopupMenuItem::new("Copy as CSV").on_click(
                                                        move |_, _, cx| {
                                                            if let Some(tab) = t_csv.upgrade() {
                                                                tab.update(cx, |this, cx| {
                                                                    this.copy_results_as(
                                                                        CopyResultsFormat::Csv,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        },
                                                    ),
                                                )
                                                .item(
                                                    PopupMenuItem::new("Copy as JSON").on_click(
                                                        move |_, _, cx| {
                                                            if let Some(tab) = t_json.upgrade() {
                                                                tab.update(cx, |this, cx| {
                                                                    this.copy_results_as(
                                                                        CopyResultsFormat::Json,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        },
                                                    ),
                                                )
                                                .item(
                                                    PopupMenuItem::new("Copy as TSV").on_click(
                                                        move |_, _, cx| {
                                                            if let Some(tab) = t_tsv.upgrade() {
                                                                tab.update(cx, |this, cx| {
                                                                    this.copy_results_as(
                                                                        CopyResultsFormat::Tsv,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        },
                                                    ),
                                                )
                                                .item(
                                                    PopupMenuItem::new("Copy as SQL INSERT")
                                                        .on_click(move |_, _, cx| {
                                                            if let Some(tab) = t_sql.upgrade() {
                                                                tab.update(cx, |this, cx| {
                                                                    this.copy_results_as(
                                                                        CopyResultsFormat::SqlInsert,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        }),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                Button::new(format!("export-menu-{tab_id}"))
                                    .secondary()
                                    .xsmall()
                                    .icon(IconName::Download)
                                    .label("Export")
                                    .dropdown_menu(move |menu, _, _| {
                                        let t_csv = tab_weak_export.clone();
                                        let t_json = tab_weak_export.clone();
                                        menu.item(
                                            PopupMenuItem::new("Export as CSV…").on_click(
                                                move |_, _, cx| {
                                                    if let Some(tab) = t_csv.upgrade() {
                                                        tab.update(cx, |_, cx| {
                                                            cx.emit(
                                                                QueryTabEvent::ExportRequested {
                                                                    format: ExportFormat::Csv,
                                                                },
                                                            );
                                                        });
                                                    }
                                                },
                                            ),
                                        )
                                        .item(
                                            PopupMenuItem::new("Export as JSON…").on_click(
                                                move |_, _, cx| {
                                                    if let Some(tab) = t_json.upgrade() {
                                                        tab.update(cx, |_, cx| {
                                                            cx.emit(
                                                                QueryTabEvent::ExportRequested {
                                                                    format: ExportFormat::Json,
                                                                },
                                                            );
                                                        });
                                                    }
                                                },
                                            ),
                                        )
                                    }),
                            )
                            .into_any_element()
                    } else {
                        Label::new("Double-click cell to edit · Right-click cell for actions")
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .into_any_element()
                    }),
            )
            .child(if show_plan {
                if let Some(plan) = &self.explain_plan {
                    self.render_explain_plan(plan, cx).into_any_element()
                } else {
                    div().into_any_element()
                }
            } else if let Some(err) = &self.error_message {
                div()
                    .flex_1()
                    .p_4()
                    .child(
                        div()
                            .p_3()
                            .rounded(px(6.))
                            .bg(theme.danger.opacity(0.1))
                            .border_1()
                            .border_color(theme.danger)
                            .child(Label::new(err.clone()).text_xs().text_color(theme.danger)),
                    )
                    .into_any_element()
            } else if col_count > 0 {
                div()
                    .id(SharedString::from(format!("grid-wrap-{tab_id}")))
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.grid_focus_handle)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.commit_inline_cell_edit(None, false, window, cx);
                            window.focus(&this.grid_focus_handle, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.table_state.update(cx, |t, _| {
                                t.delegate_mut().end_drag_selection();
                            });
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.table_state.update(cx, |t, _| {
                                t.delegate_mut().end_drag_selection();
                            });
                            cx.notify();
                        }),
                    )
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                        this.handle_grid_key_down(ev, window, cx);
                    }))
                    .child(DataTable::new(&self.table_state).stripe(true).bordered(true))
                    .into_any_element()
            } else if let Some(sum) = &self.summary {
                let msg = sum
                    .command_tag
                    .clone()
                    .unwrap_or_else(|| "Query completed with 0 rows.".into());
                div()
                    .flex_1()
                    .p_4()
                    .items_center()
                    .justify_center()
                    .child(Label::new(msg).text_sm().text_color(theme.muted_foreground))
                    .into_any_element()
            } else {
                div()
                    .v_flex()
                    .flex_1()
                    .p_4()
                    .gap_2()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(IconName::Terminal)
                            .size_6()
                            .text_color(theme.muted_foreground.opacity(0.45)),
                    )
                    .child(
                        Label::new("Press Ctrl+Enter or click Run to execute a query.")
                            .text_sm()
                            .text_color(theme.muted_foreground),
                    )
                    .into_any_element()
            })
    }

    fn render_explain_plan(&self, plan: &ExplainPlan, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let flat = plan.root.flatten();
        let root_time = plan
            .execution_time_ms
            .or(plan.root.actual_total_time_ms)
            .unwrap_or(0.0)
            .max(0.001);

        let header_stats = format!(
            "Total Cost: {:.2}{}{}",
            plan.root.total_cost.unwrap_or(0.0),
            plan.planning_time_ms
                .map(|t| format!(" · Planning: {t:.3} ms"))
                .unwrap_or_default(),
            plan.execution_time_ms
                .map(|t| format!(" · Execution: {t:.3} ms"))
                .unwrap_or_default(),
        );

        div()
            .id(SharedString::from(format!("explain-plan-{}", self.id)))
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_2()
            .child(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(6.))
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .child(Label::new(header_stats).text_xs().font_semibold()),
            )
            .children(flat.into_iter().enumerate().map(|(ix, (depth, node))| {
                let indent = (depth as f32) * 20.0;
                let is_seq = node.is_seq_scan();
                let bad_est = node.has_large_row_estimate_error();
                let target = match (&node.relation_name, &node.index_name) {
                    (Some(rel), Some(idx)) => format!(" on {rel} using {idx}"),
                    (Some(rel), None) => format!(" on {rel}"),
                    (None, Some(idx)) => format!(" using {idx}"),
                    (None, None) => String::new(),
                };
                let rows_str = match (node.actual_rows, node.plan_rows) {
                    (Some(actual), Some(est)) => format!("rows: {actual:.0} (est {est:.0})"),
                    (Some(actual), None) => format!("rows: {actual:.0}"),
                    (None, Some(est)) => format!("est rows: {est:.0}"),
                    (None, None) => String::new(),
                };
                let time_str = node
                    .actual_total_time_ms
                    .map(|t| format!(" · {t:.3} ms"))
                    .unwrap_or_default();
                let buf_str = match (node.shared_hit_blocks, node.shared_read_blocks) {
                    (Some(h), Some(r)) => format!(" · buffers: hit={h} read={r}"),
                    (Some(h), None) => format!(" · buffers: hit={h}"),
                    (None, Some(r)) => format!(" · buffers: read={r}"),
                    (None, None) => String::new(),
                };
                let detail = node
                    .filter
                    .as_ref()
                    .map(|f| format!("Filter: {f}"))
                    .or_else(|| node.index_cond.as_ref().map(|c| format!("Index Cond: {c}")));

                let time_pct = node
                    .actual_total_time_ms
                    .map(|t| ((t / root_time) * 100.0).clamp(2.0, 100.0) as f32);

                let cost_str = format!(
                    "cost {:.2}..{:.2}",
                    node.startup_cost.unwrap_or(0.0),
                    node.total_cost.unwrap_or(0.0)
                );
                let metrics_str = if rows_str.is_empty() {
                    format!("{cost_str}{time_str}{buf_str}")
                } else {
                    format!("{cost_str} · {rows_str}{time_str}{buf_str}")
                };

                div()
                    .id(SharedString::from(format!("plan-node-{}-{ix}", self.id)))
                    .v_flex()
                    .ml(px(indent))
                    .p_2()
                    .gap_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if bad_est {
                        theme.danger.opacity(0.6)
                    } else if is_seq {
                        theme.warning.opacity(0.6)
                    } else {
                        theme.border
                    })
                    .bg(theme.secondary.opacity(0.45))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Label::new(format!("{}{}", node.node_type, target))
                                            .text_xs()
                                            .font_semibold(),
                                    )
                                    .when(is_seq, |el| {
                                        el.child(
                                            div()
                                                .px_1()
                                                .rounded(px(3.))
                                                .bg(theme.warning.opacity(0.2))
                                                .text_size(px(10.))
                                                .font_semibold()
                                                .text_color(theme.warning)
                                                .child("SEQ SCAN"),
                                        )
                                    })
                                    .when(bad_est, |el| {
                                        el.child(
                                            div()
                                                .px_1()
                                                .rounded(px(3.))
                                                .bg(theme.danger.opacity(0.2))
                                                .text_size(px(10.))
                                                .font_semibold()
                                                .text_color(theme.danger)
                                                .child("EST MISMATCH"),
                                        )
                                    }),
                            )
                            .child(
                                Label::new(metrics_str)
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .when_some(time_pct, |el, pct| {
                        el.child(
                            div()
                                .w_full()
                                .h(px(3.))
                                .rounded(px(2.))
                                .bg(theme.border)
                                .child(
                                    div()
                                        .w(relative(pct / 100.0))
                                        .h_full()
                                        .rounded(px(2.))
                                        .bg(if pct > 50.0 {
                                            theme.danger
                                        } else if pct > 20.0 {
                                            theme.warning
                                        } else {
                                            theme.primary
                                        }),
                                ),
                        )
                    })
                    .when_some(detail, |el, d| {
                        el.child(
                            Label::new(d)
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        )
                    })
            }))
    }
}

fn format_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1_000 {
        format!("{ms} ms")
    } else {
        format!("{:.2} s", d.as_secs_f64())
    }
}

impl Render for QueryTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let tab_id = self.id;
        let tv_bar = self.table_viewer.as_ref().map(|tv| {
            let page = tv.page;
            let where_input = tv.where_input.clone();
            let order_input = tv.order_input.clone();
            let is_running = self.is_running;
            div()
                .h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.secondary.opacity(0.6))
                .child(
                    Icon::new(IconName::ListFilter)
                        .size_3p5()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("tv-where-{tab_id}")))
                        .flex_1()
                        .child(Input::new(&where_input).xsmall()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("tv-order-{tab_id}")))
                        .w(px(200.))
                        .child(Input::new(&order_input).xsmall()),
                )
                .child(
                    Button::new(format!("tv-apply-{tab_id}"))
                        .secondary()
                        .xsmall()
                        .disabled(is_running)
                        .icon(IconName::Check)
                        .label("Apply")
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(tv) = &mut this.table_viewer {
                                tv.page = 0;
                            }
                            this.run_table_viewer_page(window, cx);
                        })),
                )
                .child(
                    Button::new(format!("tv-prev-{tab_id}"))
                        .ghost()
                        .xsmall()
                        .disabled(is_running || page == 0)
                        .icon(IconName::ChevronLeft)
                        .label("Prev")
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(tv) = &mut this.table_viewer {
                                tv.page = tv.page.saturating_sub(1);
                            }
                            this.run_table_viewer_page(window, cx);
                        })),
                )
                .child(
                    Label::new(format!("Page {}", page + 1))
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    Button::new(format!("tv-next-{tab_id}"))
                        .ghost()
                        .xsmall()
                        .disabled(is_running)
                        .icon(IconName::ChevronRight)
                        .label("Next")
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(tv) = &mut this.table_viewer {
                                tv.page += 1;
                            }
                            this.run_table_viewer_page(window, cx);
                        })),
                )
        });

        let pending_count = self.staged_edits.pending_count();
        let is_committing = self.staged_edits.is_committing;
        let staged_bar = (pending_count > 0).then(|| {
            div()
                .h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(theme.warning.opacity(0.45))
                .bg(theme.warning.opacity(0.12))
                .child(
                    div()
                        .h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(Icon::new(IconName::Pencil).size_3p5().text_color(theme.warning))
                        .child(
                            Label::new(format!(
                                "{pending_count} uncommitted change(s) — edit more cells or Apply / Revert"
                            ))
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.warning),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            Button::new(format!("staged-preview-{tab_id}"))
                                .secondary()
                                .xsmall()
                                .disabled(is_committing)
                                .icon(IconName::FileCode)
                                .label("Preview SQL")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_inline_cell_edit(None, false, window, cx);
                                    this.preview_staged_sql(window, cx);
                                })),
                        )
                        .child(
                            Button::new(format!("staged-discard-{tab_id}"))
                                .ghost()
                                .xsmall()
                                .disabled(is_committing)
                                .icon(IconName::RotateCcw)
                                .label("Revert")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.discard_staged_changes(window, cx);
                                })),
                        )
                        .child(
                            Button::new(format!("staged-commit-{tab_id}"))
                                .primary()
                                .xsmall()
                                .disabled(is_committing)
                                .icon(IconName::Check)
                                .label(if is_committing {
                                    "Applying…"
                                } else {
                                    "Apply"
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_inline_cell_edit(None, false, window, cx);
                                    this.commit_staged_changes(window, cx);
                                })),
                        ),
                )
        });

        div()
            .v_flex()
            .size_full()
            .bg(theme.background)
            .child(self.render_toolbar(cx))
            .when_some(tv_bar, |el, bar| el.child(bar))
            .when_some(staged_bar, |el, bar| el.child(bar))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable(SharedString::from(format!("tab-split-{}", self.id)))
                        .child(
                            resizable_panel()
                                .size(px(300.))
                                .size_range(px(120.)..px(1200.))
                                .child({
                                    let tab_run_stmt = cx.entity().downgrade();
                                    let can_run = !self.is_running && self.connection.is_some();
                                    div()
                                        .h_flex()
                                        .size_full()
                                        .min_h_0()
                                        .child(SqlRunGutter::new(
                                            SharedString::from(format!("sql-gutter-{}", self.id)),
                                            self.editor_state.clone(),
                                            can_run,
                                            Rc::new(move |sql, cx| {
                                                if let Some(tab) = tab_run_stmt.upgrade() {
                                                    tab.update(cx, |this, cx| {
                                                        this.row_limit = this.default_row_limit;
                                                        this.execute_sql(sql, cx);
                                                    });
                                                }
                                            }),
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .h_full()
                                                .child(
                                                    Editor::new(&self.editor_state)
                                                        .h(relative(1.))
                                                        .w_full()
                                                        .bordered(false),
                                                ),
                                        )
                                }),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(120.)..px(1200.))
                                .child(self.render_results_panel(cx)),
                        ),
                ),
            )
            .when_some(self.table_hover.clone(), |el, info| {
                let tab_dismiss = cx.entity().downgrade();
                el.child(TableHoverOverlay::new(
                    SharedString::from(format!("table-hover-{}", self.id)),
                    self.editor_state.clone(),
                    info,
                    self.hover_zones.clone(),
                    Rc::new(move |cx| {
                        if let Some(tab) = tab_dismiss.upgrade() {
                            tab.update(cx, |this, cx| this.clear_table_hover(cx));
                        }
                    }),
                ))
            })
    }
}
