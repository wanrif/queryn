//! Core DDL modals (Create Database, Create Schema, Rename Table, Duplicate Table,
//! Alter Table, Create Index) — each with live SQL preview, Copy SQL, transaction-aware
//! execution via `execute_ddl_script`, and automatic schema tree refresh.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Disableable as _, Sizable as _, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{DbConnection, validate_default_expression};

use crate::runtime;
use crate::ui::result_grid::quote_ident;

pub type OnDdlSuccess = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type OnDdlError = Rc<dyn Fn(String, &mut Window, &mut App)>;

fn quote_lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

// ===========================================================================
// 1. Create Database Modal
// ===========================================================================

struct CreateDatabaseForm {
    conn: Arc<dyn DbConnection>,
    name_input: Entity<InputState>,
    owner_input: Entity<InputState>,
    encoding_input: Entity<InputState>,
    template_input: Entity<InputState>,
    running: bool,
    error: Option<String>,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
}

impl CreateDatabaseForm {
    fn new(
        conn: Arc<dyn DbConnection>,
        on_success: OnDdlSuccess,
        on_error: OnDdlError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            conn,
            name_input: cx.new(|cx| InputState::new(window, cx).placeholder("e.g. app_staging")),
            owner_input: cx.new(|cx| InputState::new(window, cx).placeholder("Optional owner")),
            encoding_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("UTF8")
                    .default_value("UTF8")
            }),
            template_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("Optional (e.g. template0)")),
            running: false,
            error: None,
            on_success,
            on_error,
        }
    }

    fn build_sql(&self, cx: &App) -> Result<String, String> {
        let name = self.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err("Database name is required.".into());
        }
        let owner = self.owner_input.read(cx).value().trim().to_string();
        let encoding = self.encoding_input.read(cx).value().trim().to_string();
        let template = self.template_input.read(cx).value().trim().to_string();

        let mut opts = Vec::new();
        if !owner.is_empty() {
            opts.push(format!("OWNER = {}", quote_ident(&owner)));
        }
        if !encoding.is_empty() {
            opts.push(format!("ENCODING = {}", quote_lit(&encoding)));
        }
        if !template.is_empty() {
            opts.push(format!("TEMPLATE = {}", quote_ident(&template)));
        }
        let sql = if opts.is_empty() {
            format!("CREATE DATABASE {};", quote_ident(&name))
        } else {
            format!(
                "CREATE DATABASE {} WITH {};",
                quote_ident(&name),
                opts.join(" ")
            )
        };
        Ok(sql)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let sql = match self.build_sql(cx) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.running = true;
        self.error = None;
        cx.notify();

        let conn = self.conn.clone();
        let on_success = self.on_success.clone();
        let on_error = self.on_error.clone();
        let wh = window.window_handle();
        let msg = format!("Created database: {sql}");

        cx.spawn(async move |this, cx| {
            let stmts = vec![sql];
            let res =
                runtime::run_on_tokio(async move { conn.execute_ddl_script(&stmts).await }).await;
            match res {
                Ok(()) => {
                    let _ = wh.update(cx, |_, window, cx| {
                        on_success(msg, window, cx);
                        window.close_dialog(cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |f, cx| {
                        f.running = false;
                        f.error = Some(err.clone());
                        cx.notify();
                    });
                    let _ = wh.update(cx, |_, window, cx| on_error(err, window, cx));
                }
            }
        })
        .detach();
    }
}

impl Render for CreateDatabaseForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self
            .build_sql(cx)
            .unwrap_or_else(|_| "CREATE DATABASE \"new_db\" WITH ENCODING = 'UTF8';".into());
        render_ddl_modal_shell(
            div()
                .v_flex()
                .gap_2p5()
                .child(labeled_input("Database Name", &self.name_input, cx))
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(div().flex_1().child(labeled_input(
                            "Owner (optional)",
                            &self.owner_input,
                            cx,
                        )))
                        .child(div().w(px(130.)).child(labeled_input(
                            "Encoding",
                            &self.encoding_input,
                            cx,
                        ))),
                )
                .child(labeled_input(
                    "Template (optional)",
                    &self.template_input,
                    cx,
                )),
            preview,
            self.error.clone(),
            self.running,
            "Create Database",
            "cd-submit",
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx,
        )
    }
}

pub fn open_create_database_dialog(
    conn: Arc<dyn DbConnection>,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| CreateDatabaseForm::new(conn, on_success, on_error, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Create Database")
            .w(px(540.))
            .child(form.clone())
    });
}

// ===========================================================================
// 2. Create Schema Modal
// ===========================================================================

struct CreateSchemaForm {
    conn: Arc<dyn DbConnection>,
    name_input: Entity<InputState>,
    owner_input: Entity<InputState>,
    running: bool,
    error: Option<String>,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
}

impl CreateSchemaForm {
    fn new(
        conn: Arc<dyn DbConnection>,
        on_success: OnDdlSuccess,
        on_error: OnDdlError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            conn,
            name_input: cx.new(|cx| InputState::new(window, cx).placeholder("e.g. analytics")),
            owner_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("Optional owner role")),
            running: false,
            error: None,
            on_success,
            on_error,
        }
    }

    fn build_sql(&self, cx: &App) -> Result<String, String> {
        let name = self.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err("Schema name is required.".into());
        }
        let owner = self.owner_input.read(cx).value().trim().to_string();
        if owner.is_empty() {
            Ok(format!("CREATE SCHEMA {};", quote_ident(&name)))
        } else {
            Ok(format!(
                "CREATE SCHEMA {} AUTHORIZATION {};",
                quote_ident(&name),
                quote_ident(&owner)
            ))
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let sql = match self.build_sql(cx) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.running = true;
        self.error = None;
        cx.notify();

        let conn = self.conn.clone();
        let on_success = self.on_success.clone();
        let on_error = self.on_error.clone();
        let wh = window.window_handle();
        let msg = format!("Created schema: {sql}");

        cx.spawn(async move |this, cx| {
            let stmts = vec![sql];
            let res =
                runtime::run_on_tokio(async move { conn.execute_ddl_script(&stmts).await }).await;
            match res {
                Ok(()) => {
                    let _ = wh.update(cx, |_, window, cx| {
                        on_success(msg, window, cx);
                        window.close_dialog(cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |f, cx| {
                        f.running = false;
                        f.error = Some(err.clone());
                        cx.notify();
                    });
                    let _ = wh.update(cx, |_, window, cx| on_error(err, window, cx));
                }
            }
        })
        .detach();
    }
}

impl Render for CreateSchemaForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self
            .build_sql(cx)
            .unwrap_or_else(|_| "CREATE SCHEMA \"new_schema\";".into());
        render_ddl_modal_shell(
            div()
                .v_flex()
                .gap_2p5()
                .child(labeled_input("Schema Name", &self.name_input, cx))
                .child(labeled_input(
                    "Authorization / Owner (optional)",
                    &self.owner_input,
                    cx,
                )),
            preview,
            self.error.clone(),
            self.running,
            "Create Schema",
            "cs-submit",
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx,
        )
    }
}

pub fn open_create_schema_dialog(
    conn: Arc<dyn DbConnection>,
    database: String,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| CreateSchemaForm::new(conn, on_success, on_error, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(format!("Create Schema — {database}"))
            .w(px(500.))
            .child(form.clone())
    });
}

// ===========================================================================
// 3. Rename Table Modal
// ===========================================================================

struct RenameTableForm {
    conn: Arc<dyn DbConnection>,
    schema: String,
    old_name: String,
    new_name_input: Entity<InputState>,
    running: bool,
    error: Option<String>,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
}

impl RenameTableForm {
    fn new(
        conn: Arc<dyn DbConnection>,
        schema: String,
        old_name: String,
        on_success: OnDdlSuccess,
        on_error: OnDdlError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = old_name.clone();
        let new_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("new_table_name")
                .default_value(initial)
        });
        Self {
            conn,
            schema,
            old_name,
            new_name_input,
            running: false,
            error: None,
            on_success,
            on_error,
        }
    }

    fn build_sql(&self, cx: &App) -> Result<String, String> {
        let new_name = self.new_name_input.read(cx).value().trim().to_string();
        if new_name.is_empty() {
            return Err("New table name is required.".into());
        }
        if new_name == self.old_name {
            return Err("New name must differ from the current name.".into());
        }
        Ok(format!(
            "ALTER TABLE {}.{} RENAME TO {};",
            quote_ident(&self.schema),
            quote_ident(&self.old_name),
            quote_ident(&new_name)
        ))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let sql = match self.build_sql(cx) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.running = true;
        self.error = None;
        cx.notify();

        let conn = self.conn.clone();
        let on_success = self.on_success.clone();
        let on_error = self.on_error.clone();
        let wh = window.window_handle();
        let msg = format!("Renamed table: {sql}");

        cx.spawn(async move |this, cx| {
            let stmts = vec![sql];
            let res =
                runtime::run_on_tokio(async move { conn.execute_ddl_script(&stmts).await }).await;
            match res {
                Ok(()) => {
                    let _ = wh.update(cx, |_, window, cx| {
                        on_success(msg, window, cx);
                        window.close_dialog(cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |f, cx| {
                        f.running = false;
                        f.error = Some(err.clone());
                        cx.notify();
                    });
                    let _ = wh.update(cx, |_, window, cx| on_error(err, window, cx));
                }
            }
        })
        .detach();
    }
}

impl Render for RenameTableForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.build_sql(cx).unwrap_or_else(|_| {
            format!(
                "ALTER TABLE {}.{} RENAME TO \"new_name\";",
                quote_ident(&self.schema),
                quote_ident(&self.old_name)
            )
        });
        render_ddl_modal_shell(
            labeled_input("New Table Name", &self.new_name_input, cx),
            preview,
            self.error.clone(),
            self.running,
            "Rename Table",
            "rt-submit",
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx,
        )
    }
}

pub fn open_rename_table_dialog(
    conn: Arc<dyn DbConnection>,
    schema: String,
    table: String,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
    window: &mut Window,
    cx: &mut App,
) {
    let title = format!("Rename Table — {schema}.{table}");
    let form =
        cx.new(|cx| RenameTableForm::new(conn, schema, table, on_success, on_error, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(500.)).child(form.clone())
    });
}

// ===========================================================================
// 4. Duplicate Table Modal (LIKE ... INCLUDING ALL, optionally with data)
// ===========================================================================

struct DuplicateTableForm {
    conn: Arc<dyn DbConnection>,
    schema: String,
    source_table: String,
    new_name_input: Entity<InputState>,
    include_data: bool,
    running: bool,
    error: Option<String>,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
}

impl DuplicateTableForm {
    fn new(
        conn: Arc<dyn DbConnection>,
        schema: String,
        source_table: String,
        on_success: OnDdlSuccess,
        on_error: OnDdlError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_copy = format!("{source_table}_copy");
        let new_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("new_table_name")
                .default_value(default_copy)
        });
        Self {
            conn,
            schema,
            source_table,
            new_name_input,
            include_data: false,
            running: false,
            error: None,
            on_success,
            on_error,
        }
    }

    fn build_statements(&self, cx: &App) -> Result<Vec<String>, String> {
        let new_name = self.new_name_input.read(cx).value().trim().to_string();
        if new_name.is_empty() {
            return Err("Target table name is required.".into());
        }
        let q_schema = quote_ident(&self.schema);
        let q_src = quote_ident(&self.source_table);
        let q_dst = quote_ident(&new_name);
        let mut stmts = vec![format!(
            "CREATE TABLE {q_schema}.{q_dst} (LIKE {q_schema}.{q_src} INCLUDING ALL);"
        )];
        if self.include_data {
            stmts.push(format!(
                "INSERT INTO {q_schema}.{q_dst} SELECT * FROM {q_schema}.{q_src};"
            ));
        }
        Ok(stmts)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let stmts = match self.build_statements(cx) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.running = true;
        self.error = None;
        cx.notify();

        let conn = self.conn.clone();
        let on_success = self.on_success.clone();
        let on_error = self.on_error.clone();
        let wh = window.window_handle();
        let dst = self.new_name_input.read(cx).value().trim().to_string();
        let msg = format!(
            "Duplicated {}.{} → {}.{}",
            self.schema, self.source_table, self.schema, dst
        );

        cx.spawn(async move |this, cx| {
            let res =
                runtime::run_on_tokio(async move { conn.execute_ddl_script(&stmts).await }).await;
            match res {
                Ok(()) => {
                    let _ = wh.update(cx, |_, window, cx| {
                        on_success(msg, window, cx);
                        window.close_dialog(cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |f, cx| {
                        f.running = false;
                        f.error = Some(err.clone());
                        cx.notify();
                    });
                    let _ = wh.update(cx, |_, window, cx| on_error(err, window, cx));
                }
            }
        })
        .detach();
    }
}

impl Render for DuplicateTableForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self
            .build_statements(cx)
            .map(|s| s.join("\n"))
            .unwrap_or_default();
        render_ddl_modal_shell(
            div()
                .v_flex()
                .gap_2p5()
                .child(labeled_input("New Table Name", &self.new_name_input, cx))
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Switch::new("dup-include-data")
                                .checked(self.include_data)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.include_data = *checked;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Label::new("Copy all existing rows (wrapped in a transaction)")
                                .text_xs(),
                        ),
                ),
            preview,
            self.error.clone(),
            self.running,
            "Duplicate Table",
            "dt-submit",
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx,
        )
    }
}

pub fn open_duplicate_table_dialog(
    conn: Arc<dyn DbConnection>,
    schema: String,
    table: String,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
    window: &mut Window,
    cx: &mut App,
) {
    let title = format!("Duplicate Table — {schema}.{table}");
    let form =
        cx.new(|cx| DuplicateTableForm::new(conn, schema, table, on_success, on_error, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(560.)).child(form.clone())
    });
}

// ===========================================================================
// 5. Alter Table Modal (Add / Drop / Rename Column)
// ===========================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
enum AlterMode {
    AddColumn,
    DropColumn,
    RenameColumn,
}

struct AlterTableForm {
    conn: Arc<dyn DbConnection>,
    schema: String,
    table: String,
    mode: AlterMode,
    col_name_input: Entity<InputState>,
    new_name_input: Entity<InputState>,
    col_type_input: Entity<InputState>,
    default_input: Entity<InputState>,
    not_null: bool,
    cascade: bool,
    running: bool,
    error: Option<String>,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
}

impl AlterTableForm {
    fn new(
        conn: Arc<dyn DbConnection>,
        schema: String,
        table: String,
        on_success: OnDdlSuccess,
        on_error: OnDdlError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            conn,
            schema,
            table,
            mode: AlterMode::AddColumn,
            col_name_input: cx.new(|cx| InputState::new(window, cx).placeholder("column_name")),
            new_name_input: cx.new(|cx| InputState::new(window, cx).placeholder("new_column_name")),
            col_type_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("TEXT")
                    .default_value("TEXT")
            }),
            default_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("Optional default (e.g. now())")),
            not_null: false,
            cascade: false,
            running: false,
            error: None,
            on_success,
            on_error,
        }
    }

    fn build_sql(&self, cx: &App) -> Result<String, String> {
        let qualified = format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.table));
        let col_name = self.col_name_input.read(cx).value().trim().to_string();
        if col_name.is_empty() {
            return Err("Column name is required.".into());
        }
        match self.mode {
            AlterMode::AddColumn => {
                let dtype = self.col_type_input.read(cx).value().trim().to_string();
                if dtype.is_empty() {
                    return Err("Data type is required.".into());
                }
                let def = self.default_input.read(cx).value().trim().to_string();
                validate_default_expression(&def)?;
                let mut sql = format!(
                    "ALTER TABLE {qualified} ADD COLUMN {} {dtype}",
                    quote_ident(&col_name)
                );
                if self.not_null {
                    sql.push_str(" NOT NULL");
                }
                if !def.is_empty() {
                    sql.push_str(&format!(" DEFAULT {def}"));
                }
                sql.push(';');
                Ok(sql)
            }
            AlterMode::DropColumn => {
                let mode = if self.cascade { "CASCADE" } else { "RESTRICT" };
                Ok(format!(
                    "ALTER TABLE {qualified} DROP COLUMN {} {mode};",
                    quote_ident(&col_name)
                ))
            }
            AlterMode::RenameColumn => {
                let new_name = self.new_name_input.read(cx).value().trim().to_string();
                if new_name.is_empty() {
                    return Err("New column name is required.".into());
                }
                Ok(format!(
                    "ALTER TABLE {qualified} RENAME COLUMN {} TO {};",
                    quote_ident(&col_name),
                    quote_ident(&new_name)
                ))
            }
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let sql = match self.build_sql(cx) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.running = true;
        self.error = None;
        cx.notify();

        let conn = self.conn.clone();
        let on_success = self.on_success.clone();
        let on_error = self.on_error.clone();
        let wh = window.window_handle();
        let msg = format!("Altered {}.{}: {sql}", self.schema, self.table);

        cx.spawn(async move |this, cx| {
            let stmts = vec![sql];
            let res =
                runtime::run_on_tokio(async move { conn.execute_ddl_script(&stmts).await }).await;
            match res {
                Ok(()) => {
                    let _ = wh.update(cx, |_, window, cx| {
                        on_success(msg, window, cx);
                        window.close_dialog(cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |f, cx| {
                        f.running = false;
                        f.error = Some(err.clone());
                        cx.notify();
                    });
                    let _ = wh.update(cx, |_, window, cx| on_error(err, window, cx));
                }
            }
        })
        .detach();
    }
}

impl Render for AlterTableForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.build_sql(cx).unwrap_or_else(|e| format!("-- {e}"));
        let mode = self.mode;

        let mode_bar = div()
            .h_flex()
            .gap_2()
            .child(
                Button::new("alt-mode-add")
                    .small()
                    .when(mode == AlterMode::AddColumn, |b| b.primary())
                    .when(mode != AlterMode::AddColumn, |b| b.secondary())
                    .label("Add Column")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mode = AlterMode::AddColumn;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("alt-mode-drop")
                    .small()
                    .when(mode == AlterMode::DropColumn, |b| b.danger())
                    .when(mode != AlterMode::DropColumn, |b| b.secondary())
                    .label("Drop Column")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mode = AlterMode::DropColumn;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("alt-mode-rename")
                    .small()
                    .when(mode == AlterMode::RenameColumn, |b| b.primary())
                    .when(mode != AlterMode::RenameColumn, |b| b.secondary())
                    .label("Rename Column")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mode = AlterMode::RenameColumn;
                        cx.notify();
                    })),
            );

        let body = div()
            .v_flex()
            .gap_2p5()
            .child(mode_bar)
            .child(labeled_input("Column Name", &self.col_name_input, cx))
            .when(mode == AlterMode::AddColumn, |el| {
                el.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(div().w(px(180.)).child(labeled_input(
                            "Data Type",
                            &self.col_type_input,
                            cx,
                        )))
                        .child(div().flex_1().child(labeled_input(
                            "Default (optional)",
                            &self.default_input,
                            cx,
                        ))),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(Switch::new("alt-add-nn").checked(self.not_null).on_click(
                            cx.listener(|this, checked: &bool, _, cx| {
                                this.not_null = *checked;
                                cx.notify();
                            }),
                        ))
                        .child(Label::new("NOT NULL").text_xs()),
                )
            })
            .when(mode == AlterMode::DropColumn, |el| {
                el.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Switch::new("alt-drop-cascade")
                                .checked(self.cascade)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.cascade = *checked;
                                    cx.notify();
                                })),
                        )
                        .child(Label::new("CASCADE (drop dependent objects)").text_xs()),
                )
            })
            .when(mode == AlterMode::RenameColumn, |el| {
                el.child(labeled_input("New Column Name", &self.new_name_input, cx))
            });

        render_ddl_modal_shell(
            body,
            preview,
            self.error.clone(),
            self.running,
            "Alter Table",
            "at-submit",
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx,
        )
    }
}

pub fn open_alter_table_dialog(
    conn: Arc<dyn DbConnection>,
    schema: String,
    table: String,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
    window: &mut Window,
    cx: &mut App,
) {
    let title = format!("Alter Table — {schema}.{table}");
    let form =
        cx.new(|cx| AlterTableForm::new(conn, schema, table, on_success, on_error, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(580.)).child(form.clone())
    });
}

// ===========================================================================
// 6. Create Index Modal (unique, method, CONCURRENTLY, optional WHERE)
// ===========================================================================

const INDEX_METHODS: [&str; 5] = ["btree", "hash", "gin", "gist", "brin"];

struct CreateIndexForm {
    conn: Arc<dyn DbConnection>,
    schema: String,
    table: String,
    name_input: Entity<InputState>,
    columns_input: Entity<InputState>,
    where_input: Entity<InputState>,
    method: &'static str,
    unique: bool,
    concurrently: bool,
    running: bool,
    error: Option<String>,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
}

impl CreateIndexForm {
    fn new(
        conn: Arc<dyn DbConnection>,
        schema: String,
        table: String,
        on_success: OnDdlSuccess,
        on_error: OnDdlError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_name = format!("idx_{table}_");
        Self {
            conn,
            schema,
            table,
            name_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("idx_table_column")
                    .default_value(default_name)
            }),
            columns_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("e.g. email or created_at DESC")),
            where_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optional partial predicate (e.g. deleted_at IS NULL)")
            }),
            method: "btree",
            unique: false,
            concurrently: false,
            running: false,
            error: None,
            on_success,
            on_error,
        }
    }

    fn build_sql(&self, cx: &App) -> Result<String, String> {
        let idx_name = self.name_input.read(cx).value().trim().to_string();
        let cols = self.columns_input.read(cx).value().trim().to_string();
        if idx_name.is_empty() {
            return Err("Index name is required.".into());
        }
        if cols.is_empty() {
            return Err("At least one column or expression is required.".into());
        }
        let where_clause = self.where_input.read(cx).value().trim().to_string();
        validate_default_expression(&where_clause)?;

        let uq = if self.unique { "UNIQUE " } else { "" };
        let conc = if self.concurrently {
            "CONCURRENTLY "
        } else {
            ""
        };
        let mut sql = format!(
            "CREATE {uq}INDEX {conc}{} ON {}.{} USING {} ({cols})",
            quote_ident(&idx_name),
            quote_ident(&self.schema),
            quote_ident(&self.table),
            self.method
        );
        if !where_clause.is_empty() {
            sql.push_str(&format!(" WHERE {where_clause}"));
        }
        sql.push(';');
        Ok(sql)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let sql = match self.build_sql(cx) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.running = true;
        self.error = None;
        cx.notify();

        let conn = self.conn.clone();
        let on_success = self.on_success.clone();
        let on_error = self.on_error.clone();
        let wh = window.window_handle();
        let msg = format!("Created index: {sql}");

        cx.spawn(async move |this, cx| {
            let stmts = vec![sql];
            let res =
                runtime::run_on_tokio(async move { conn.execute_ddl_script(&stmts).await }).await;
            match res {
                Ok(()) => {
                    let _ = wh.update(cx, |_, window, cx| {
                        on_success(msg, window, cx);
                        window.close_dialog(cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |f, cx| {
                        f.running = false;
                        f.error = Some(err.clone());
                        cx.notify();
                    });
                    let _ = wh.update(cx, |_, window, cx| on_error(err, window, cx));
                }
            }
        })
        .detach();
    }
}

impl Render for CreateIndexForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.build_sql(cx).unwrap_or_else(|e| format!("-- {e}"));
        let standalone_note = !self.conn.capabilities().transactional_ddl
            || preview.to_ascii_uppercase().contains("CONCURRENTLY");

        let body = div()
            .v_flex()
            .gap_2p5()
            .child(labeled_input("Index Name", &self.name_input, cx))
            .child(labeled_input(
                "Columns / Expressions",
                &self.columns_input,
                cx,
            ))
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        Label::new("Access Method")
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_1p5()
                            .children(INDEX_METHODS.into_iter().map(|m| {
                                let active = self.method == m;
                                Button::new(format!("idx-m-{m}"))
                                    .xsmall()
                                    .when(active, |b| b.primary())
                                    .when(!active, |b| b.secondary())
                                    .label(m)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.method = m;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_4()
                    .items_center()
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(Switch::new("idx-unique").checked(self.unique).on_click(
                                cx.listener(|this, checked: &bool, _, cx| {
                                    this.unique = *checked;
                                    cx.notify();
                                }),
                            ))
                            .child(Label::new("UNIQUE").text_xs()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("idx-concurrently")
                                    .checked(self.concurrently)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.concurrently = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(Label::new("CONCURRENTLY (runs outside transaction)").text_xs()),
                    ),
            )
            .child(labeled_input(
                "Partial Index WHERE (optional)",
                &self.where_input,
                cx,
            ))
            .when(standalone_note, |el| {
                el.child(
                    Label::new("Note: CREATE INDEX CONCURRENTLY runs outside a transaction block.")
                        .text_xs()
                        .text_color(cx.theme().warning),
                )
            });

        render_ddl_modal_shell(
            body,
            preview,
            self.error.clone(),
            self.running,
            "Create Index",
            "ci-submit",
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx,
        )
    }
}

pub fn open_create_index_dialog(
    conn: Arc<dyn DbConnection>,
    schema: String,
    table: String,
    on_success: OnDdlSuccess,
    on_error: OnDdlError,
    window: &mut Window,
    cx: &mut App,
) {
    let title = format!("Create Index — {schema}.{table}");
    let form =
        cx.new(|cx| CreateIndexForm::new(conn, schema, table, on_success, on_error, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(580.)).child(form.clone())
    });
}

// ===========================================================================
// Shared UI helpers
// ===========================================================================

fn labeled_input(label: &'static str, input: &Entity<InputState>, cx: &App) -> impl IntoElement {
    div()
        .v_flex()
        .gap_1()
        .child(
            Label::new(label)
                .text_xs()
                .font_medium()
                .text_color(cx.theme().muted_foreground),
        )
        .child(Input::new(input).small())
}

#[allow(clippy::too_many_arguments)]
fn render_ddl_modal_shell(
    body: impl IntoElement,
    preview_sql: String,
    error: Option<String>,
    running: bool,
    submit_label: &'static str,
    submit_id: &'static str,
    on_submit: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let copy_sql = preview_sql.clone();
    div()
        .v_flex()
        .gap_3()
        .w_full()
        .child(body)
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
                        .child(
                            Button::new(format!("{submit_id}-copy"))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .label("Copy SQL")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_sql.clone(),
                                    ));
                                }),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{submit_id}-preview")))
                        .p_2p5()
                        .max_h(px(120.))
                        .overflow_y_scroll()
                        .rounded(px(6.))
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .child(preview_sql),
                ),
        )
        .when_some(error, |el, err| {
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
        .child(
            div()
                .h_flex()
                .pt_2()
                .justify_end()
                .gap_2()
                .child(
                    Button::new(format!("{submit_id}-cancel"))
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new(submit_id)
                        .primary()
                        .small()
                        .disabled(running)
                        .icon(IconName::Check)
                        .label(if running {
                            "Executing…"
                        } else {
                            submit_label
                        })
                        .on_click(on_submit),
                ),
        )
}
