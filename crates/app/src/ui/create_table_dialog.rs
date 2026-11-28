use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{
    Disableable as _, Icon, IndexPath, Sizable as _, StyledExt as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{DbConnection, validate_default_expression};

use crate::runtime;
use crate::ui::result_grid::quote_ident;

const PG_DATA_TYPES: &[&str] = &[
    "BIGSERIAL",
    "SERIAL",
    "SMALLSERIAL",
    "UUID",
    "TEXT",
    "VARCHAR(255)",
    "VARCHAR(100)",
    "VARCHAR(50)",
    "CHAR(1)",
    "INTEGER",
    "BIGINT",
    "SMALLINT",
    "BOOLEAN",
    "NUMERIC",
    "NUMERIC(12, 2)",
    "DOUBLE PRECISION",
    "REAL",
    "TIMESTAMPTZ",
    "TIMESTAMP",
    "DATE",
    "TIME",
    "INTERVAL",
    "JSONB",
    "JSON",
    "BYTEA",
    "INET",
    "CIDR",
    "TEXT[]",
    "INTEGER[]",
];

pub type OnTableCreated = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type OnTableCreateError = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type OnOpenCreateSql = Rc<dyn Fn(String, String, &mut Window, &mut App)>;

struct ColumnDraft {
    id: usize,
    name_input: Entity<InputState>,
    type_select: Entity<SelectState<SearchableVec<SharedString>>>,
    _type_sub: Subscription,
    default_input: Entity<InputState>,
    is_pk: bool,
    not_null: bool,
    is_unique: bool,
    is_identity: bool,
}

pub struct CreateTableFormState {
    connection: Arc<dyn DbConnection>,
    database: String,
    schema: String,
    table_name_input: Entity<InputState>,
    columns: Vec<ColumnDraft>,
    fk_input: Entity<InputState>,
    check_input: Entity<InputState>,
    next_col_id: usize,
    is_creating: bool,
    error_message: Option<String>,
    on_created: OnTableCreated,
    on_error: OnTableCreateError,
    on_open_sql: OnOpenCreateSql,
}

impl CreateTableFormState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        connection: Arc<dyn DbConnection>,
        database: String,
        schema: String,
        on_created: OnTableCreated,
        on_error: OnTableCreateError,
        on_open_sql: OnOpenCreateSql,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let table_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("e.g. users, orders, audit_logs")
        });

        let id_col = Self::make_column(
            1,
            "id",
            "BIGSERIAL",
            "",
            true,
            true,
            false,
            window,
            cx,
        );
        let created_at_col = Self::make_column(
            2,
            "created_at",
            "TIMESTAMPTZ",
            "now()",
            false,
            true,
            false,
            window,
            cx,
        );

        let fk_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional FK: col REFERENCES other_table(id) ON DELETE CASCADE")
        });
        let check_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional CHECK: amount >= 0")
        });

        Self {
            connection,
            database,
            schema,
            table_name_input,
            columns: vec![id_col, created_at_col],
            fk_input,
            check_input,
            next_col_id: 3,
            is_creating: false,
            error_message: None,
            on_created,
            on_error,
            on_open_sql,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_column(
        id: usize,
        name: &str,
        data_type: &str,
        default_val: &str,
        is_pk: bool,
        not_null: bool,
        is_unique: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ColumnDraft {
        let name_val = name.to_string();
        let type_val = data_type.to_string();
        let def_val = default_val.to_string();
        let name_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("column_name");
            if name_val.is_empty() {
                s
            } else {
                s.default_value(name_val)
            }
        });
        let type_items: Vec<SharedString> = PG_DATA_TYPES
            .iter()
            .map(|&t| SharedString::from(t))
            .collect();
        let initial_row = PG_DATA_TYPES
            .iter()
            .position(|t| t.eq_ignore_ascii_case(&type_val))
            .unwrap_or(4); // default to TEXT
        let type_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(type_items),
                Some(IndexPath::default().row(initial_row)),
                window,
                cx,
            )
            .searchable(true)
        });
        let _type_sub = cx.subscribe(
            &type_select,
            |_this, _, _event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                cx.notify();
            },
        );
        let default_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("Optional default");
            if def_val.is_empty() {
                s
            } else {
                s.default_value(def_val)
            }
        });
        ColumnDraft {
            id,
            name_input,
            type_select,
            _type_sub,
            default_input,
            is_pk,
            not_null,
            is_unique,
            is_identity: false,
        }
    }

    fn add_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_col_id;
        self.next_col_id += 1;
        let col = Self::make_column(id, "", "TEXT", "", false, false, false, window, cx);
        self.columns.push(col);
        cx.notify();
    }

    fn remove_column(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.columns.len() <= 1 {
            return;
        }
        self.columns.retain(|c| c.id != id);
        cx.notify();
    }

    fn build_ddl(&self, cx: &App) -> Result<(String, String), String> {
        let raw_table = self.table_name_input.read(cx).value().trim().to_string();
        if raw_table.is_empty() {
            return Err("Table name is required.".into());
        }

        let mut col_defs = Vec::new();
        let mut pk_cols = Vec::new();

        for (idx, col) in self.columns.iter().enumerate() {
            let name = col.name_input.read(cx).value().trim().to_string();
            let dtype = col
                .type_select
                .read(cx)
                .selected_value()
                .map(|v| v.to_string())
                .unwrap_or_default();
            let default_expr = col.default_input.read(cx).value().trim().to_string();
            validate_default_expression(&default_expr)?;

            if name.is_empty() {
                return Err(format!("Column #{} name is required.", idx + 1));
            }
            if dtype.is_empty() {
                return Err(format!("Column '{name}' data type is required."));
            }

            let q_col = quote_ident(&name);
            let mut def = format!("    {q_col} {dtype}");
            if col.is_identity {
                def.push_str(" GENERATED BY DEFAULT AS IDENTITY");
            }
            if col.not_null || col.is_pk {
                def.push_str(" NOT NULL");
            }
            if col.is_unique && !col.is_pk {
                def.push_str(" UNIQUE");
            }
            if !col.is_identity && !default_expr.is_empty() {
                def.push_str(&format!(" DEFAULT {default_expr}"));
            }
            col_defs.push(def);

            if col.is_pk {
                pk_cols.push(q_col);
            }
        }

        if col_defs.is_empty() {
            return Err("At least one column is required.".into());
        }

        if !pk_cols.is_empty() {
            col_defs.push(format!("    PRIMARY KEY ({})", pk_cols.join(", ")));
        }

        let fk_raw = self.fk_input.read(cx).value().trim().to_string();
        if !fk_raw.is_empty() {
            validate_default_expression(&fk_raw)?;
            if let Some((col_part, ref_part)) = fk_raw.split_once("REFERENCES") {
                let col_clean = col_part.trim();
                let ref_clean = ref_part.trim();
                if !col_clean.is_empty() && !ref_clean.is_empty() {
                    col_defs.push(format!(
                        "    FOREIGN KEY ({}) REFERENCES {ref_clean}",
                        quote_ident(col_clean)
                    ));
                }
            } else {
                col_defs.push(format!("    FOREIGN KEY {fk_raw}"));
            }
        }

        let check_raw = self.check_input.read(cx).value().trim().to_string();
        if !check_raw.is_empty() {
            validate_default_expression(&check_raw)?;
            col_defs.push(format!("    CHECK ({check_raw})"));
        }

        let qualified = format!("{}.{}", quote_ident(&self.schema), quote_ident(&raw_table));
        let sql = format!("CREATE TABLE {qualified} (\n{}\n);", col_defs.join(",\n"));
        Ok((raw_table, sql))
    }

    fn preview_sql(&self, cx: &App) -> String {
        match self.build_ddl(cx) {
            Ok((_, sql)) => sql,
            Err(_) => {
                let raw_table = self.table_name_input.read(cx).value().trim().to_string();
                let tbl = if raw_table.is_empty() {
                    "new_table"
                } else {
                    raw_table.as_str()
                };
                let qualified = format!("{}.{}", quote_ident(&self.schema), quote_ident(tbl));
                let mut lines = Vec::new();
                let mut pks = Vec::new();
                for col in &self.columns {
                    let name = col.name_input.read(cx).value().trim().to_string();
                    let dtype = col
                        .type_select
                        .read(cx)
                        .selected_value()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "TEXT".into());
                    let default_expr = col.default_input.read(cx).value().trim().to_string();
                    let n = if name.is_empty() { "column" } else { name.as_str() };
                    let t = if dtype.is_empty() { "TEXT" } else { dtype.as_str() };
                    let q_col = quote_ident(n);
                    let mut def = format!("    {q_col} {t}");
                    if col.not_null || col.is_pk {
                        def.push_str(" NOT NULL");
                    }
                    if col.is_unique && !col.is_pk {
                        def.push_str(" UNIQUE");
                    }
                    if !default_expr.is_empty() {
                        def.push_str(&format!(" DEFAULT {default_expr}"));
                    }
                    lines.push(def);
                    if col.is_pk {
                        pks.push(q_col);
                    }
                }
                if !pks.is_empty() {
                    lines.push(format!("    PRIMARY KEY ({})", pks.join(", ")));
                }
                format!("CREATE TABLE {qualified} (\n{}\n);", lines.join(",\n"))
            }
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_creating {
            return;
        }
        let (table_name, sql) = match self.build_ddl(cx) {
            Ok(v) => v,
            Err(err) => {
                self.error_message = Some(err);
                cx.notify();
                return;
            }
        };

        self.is_creating = true;
        self.error_message = None;
        cx.notify();

        let conn = self.connection.clone();
        let on_created = self.on_created.clone();
        let on_error = self.on_error.clone();
        let window_handle = window.window_handle();
        let schema = self.schema.clone();

        cx.spawn(async move |this, cx| {
            let sql_exec = sql.clone();
            let res = runtime::run_on_tokio(async move {
                conn.execute_batch(&sql_exec)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;

            match res {
                Ok(()) => {
                    let _ = window_handle.update(cx, |_, window, cx| {
                        on_created(format!("{schema}.{table_name}"), window, cx);
                        window.close_dialog(cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |form, cx| {
                        form.is_creating = false;
                        form.error_message = Some(err.clone());
                        cx.notify();
                    });
                    let _ = window_handle.update(cx, |_, window, cx| {
                        on_error(err, window, cx);
                    });
                }
            }
        })
        .detach();
    }
}

impl Render for CreateTableFormState {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let preview = self.preview_sql(cx);
        let can_remove = self.columns.len() > 1;
        let is_creating = self.is_creating;

        div()
            .v_flex()
            .gap_3()
            .w_full()
            // Context subtitle + Table Name
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .items_end()
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .gap_1()
                            .child(
                                Label::new("Table Name")
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(Input::new(&self.table_name_input).small()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_1p5()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(6.))
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .items_center()
                            .child(
                                Icon::new(IconName::Layers)
                                    .size_3p5()
                                    .text_color(theme.primary),
                            )
                            .child(
                                Label::new(format!("{}.{}", self.database, self.schema))
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                    ),
            )
            // Columns section header
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Icon::new(IconName::Columns3)
                                    .size_3p5()
                                    .text_color(theme.primary),
                            )
                            .child(
                                Label::new(format!("Columns ({})", self.columns.len()))
                                    .text_xs()
                                    .font_semibold(),
                            ),
                    )
                    .child(
                        Button::new("ct-add-col")
                            .secondary()
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("Add Column")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_column(window, cx);
                            })),
                    ),
            )
            // Column header labels
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .px_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(div().w(px(155.)).child("Name"))
                    .child(div().w(px(160.)).child("Data Type"))
                    .child(div().flex_1().child("Default"))
                    .child(div().w(px(150.)).child("Constraints"))
                    .child(div().w(px(26.))),
            )
            // Scrollable column list
            .child(
                div()
                    .id("ct-columns-scroll")
                    .v_flex()
                    .gap_1p5()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .children(self.columns.iter().map(|col| {
                        let col_id = col.id;
                        let is_pk = col.is_pk;
                        let not_null = col.not_null || col.is_pk;
                        let is_unique = col.is_unique;

                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .w(px(155.))
                                    .child(Input::new(&col.name_input).xsmall()),
                            )
                            .child(
                                div().w(px(160.)).child(
                                    Select::new(&col.type_select)
                                        .xsmall()
                                        .placeholder("Select type")
                                        .search_placeholder("Search type…"),
                                ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&col.default_input).xsmall()),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .gap_1()
                                    .w(px(150.))
                                    .child(
                                        Button::new(format!("ct-pk-{col_id}"))
                                            .xsmall()
                                            .when(is_pk, |b| b.primary())
                                            .when(!is_pk, |b| b.secondary())
                                            .label("PK")
                                            .tooltip("Primary Key")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(c) =
                                                    this.columns.iter_mut().find(|c| c.id == col_id)
                                                {
                                                    c.is_pk = !c.is_pk;
                                                    if c.is_pk {
                                                        c.not_null = true;
                                                    }
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new(format!("ct-nn-{col_id}"))
                                            .xsmall()
                                            .when(not_null, |b| b.primary())
                                            .when(!not_null, |b| b.secondary())
                                            .disabled(is_pk)
                                            .label("NN")
                                            .tooltip("NOT NULL")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(c) =
                                                    this.columns.iter_mut().find(|c| c.id == col_id)
                                                {
                                                    c.not_null = !c.not_null;
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new(format!("ct-uq-{col_id}"))
                                            .xsmall()
                                            .when(is_unique, |b| b.primary())
                                            .when(!is_unique, |b| b.secondary())
                                            .label("UQ")
                                            .tooltip("UNIQUE")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(c) =
                                                    this.columns.iter_mut().find(|c| c.id == col_id)
                                                {
                                                    c.is_unique = !c.is_unique;
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child({
                                        let is_ident = col.is_identity;
                                        Button::new(format!("ct-id-{col_id}"))
                                            .xsmall()
                                            .when(is_ident, |b| b.primary())
                                            .when(!is_ident, |b| b.secondary())
                                            .label("ID")
                                            .tooltip("GENERATED BY DEFAULT AS IDENTITY")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(c) =
                                                    this.columns.iter_mut().find(|c| c.id == col_id)
                                                {
                                                    c.is_identity = !c.is_identity;
                                                    cx.notify();
                                                }
                                            }))
                                    }),
                            )
                            .child(
                                Button::new(format!("ct-rm-{col_id}"))
                                    .ghost()
                                    .xsmall()
                                    .disabled(!can_remove)
                                    .icon(IconName::Trash)
                                    .tooltip("Remove column")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_column(col_id, cx);
                                    })),
                            )
                    })),
            )
            // Table-level Foreign Key & CHECK constraints
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .gap_1()
                            .child(
                                Label::new("Foreign Key (optional)")
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(Input::new(&self.fk_input).xsmall()),
                    )
                    .child(
                        div()
                            .v_flex()
                            .w(px(230.))
                            .gap_1()
                            .child(
                                Label::new("CHECK Constraint (optional)")
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(Input::new(&self.check_input).xsmall()),
                    ),
            )
            // Live SQL Preview
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Label::new("SQL Preview")
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground),
                            )
                            .child({
                                let copy_preview = preview.clone();
                                Button::new("ct-copy-sql")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Copy)
                                    .label("Copy SQL")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_preview.clone(),
                                        ));
                                    })
                            }),
                    )
                    .child(
                        div()
                            .id("ct-sql-preview")
                            .p_2p5()
                            .max_h(px(130.))
                            .overflow_y_scroll()
                            .rounded(px(6.))
                            .bg(theme.secondary.opacity(0.65))
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(preview.clone()),
                    ),
            )
            // Error banner (if any)
            .when_some(self.error_message.clone(), |el, err| {
                el.child(
                    div()
                        .p_2()
                        .rounded(px(6.))
                        .bg(theme.danger.opacity(0.12))
                        .border_1()
                        .border_color(theme.danger)
                        .child(Label::new(err).text_xs().text_color(theme.danger)),
                )
            })
            // Footer buttons
            .child(
                div()
                    .h_flex()
                    .pt_2()
                    .items_center()
                    .justify_between()
                    .child(
                        Button::new("ct-open-sql")
                            .secondary()
                            .small()
                            .icon(IconName::FileCode)
                            .label("Open in SQL Editor")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let title = format!("Create Table ({})", this.schema);
                                let sql = this.preview_sql(cx);
                                let cb = this.on_open_sql.clone();
                                cb(title, sql, window, cx);
                                window.close_dialog(cx);
                            })),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                Button::new("ct-cancel")
                                    .ghost()
                                    .small()
                                    .label("Cancel")
                                    .on_click(|_, window, cx| {
                                        window.close_dialog(cx);
                                    }),
                            )
                            .child(
                                Button::new("ct-submit")
                                    .primary()
                                    .small()
                                    .disabled(is_creating)
                                    .icon(IconName::Check)
                                    .label(if is_creating {
                                        "Creating…"
                                    } else {
                                        "Create Table"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

/// Open the Create Table modal dialog for the given database and schema.
#[allow(clippy::too_many_arguments)]
pub fn open_create_table_dialog(
    connection: Arc<dyn DbConnection>,
    database: String,
    schema: String,
    on_created: OnTableCreated,
    on_error: OnTableCreateError,
    on_open_sql: OnOpenCreateSql,
    window: &mut Window,
    cx: &mut App,
) {
    let title = format!("Create Table — {database}.{schema}");
    let form = cx.new(|cx| {
        CreateTableFormState::new(
            connection,
            database,
            schema,
            on_created,
            on_error,
            on_open_sql,
            window,
            cx,
        )
    });

    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .w(px(720.))
            .child(form.clone())
    });
}
