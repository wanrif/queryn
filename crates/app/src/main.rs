#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(debug_assertions)]
mod dev_state;
mod drivers;
mod platform;
mod runtime;
mod ui;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use chrono::Utc;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::theme::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{
    AppSettings, ConnectionConfig, ConnectionEnvironment, DbConnection, ObjectKind,
    QueryHistoryEntry, SavedQuery, SecretPassword, ThemePreference, export_rows_to_csv,
    export_rows_to_json,
};
use queryn_storage::{Keychain, LocalStorage};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

use crate::ui::connection_dialog::open_connection_dialog;
use crate::ui::create_table_dialog::open_create_table_dialog;
use crate::ui::ddl_confirm_dialog::{DestructiveDdlKind, open_ddl_confirm_dialog};
use crate::ui::ddl_modals::{
    open_alter_table_dialog, open_create_database_dialog, open_create_index_dialog,
    open_create_schema_dialog, open_duplicate_table_dialog, open_rename_table_dialog,
};
use crate::ui::editor_tabs::{
    ExportFormat, QueryTab, QueryTabEvent, TabConnectionBinding, ToastKind,
};
use crate::ui::erd_view::{ErdView, ErdViewEvent};
use crate::ui::history_panel::{HistoryPanelEvent, HistoryPanelView};
use crate::ui::quick_search::{QuickSearchEntry, QuickSearchEvent, QuickSearchModal};
use crate::ui::saved_queries_panel::{
    SavedQueriesPanelEvent, SavedQueriesPanelView, open_save_query_dialog,
};
use crate::ui::schema_browser::{SchemaBrowserEvent, SchemaBrowserView};
use crate::ui::settings_page::{SettingsPageEvent, SettingsPageView};

actions!(
    queryn,
    [
        Quit,
        RunQuery,
        NewTab,
        CloseTab,
        CancelQuery,
        FormatSql,
        OpenSettings,
        QuickSearch
    ]
);

/// Drag payload for reordering editor/table tabs in the tab bar.
#[derive(Clone, Debug)]
struct DraggedTab {
    index: usize,
    title: String,
    is_table: bool,
}

/// Floating preview pill rendered under the cursor while dragging a tab.
struct DraggedTabView {
    title: String,
    is_table: bool,
}

impl Render for DraggedTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let icon = if self.is_table {
            IconName::Table2
        } else {
            IconName::FileCode
        };
        div()
            .h_flex()
            .gap_1p5()
            .px_2p5()
            .py_1()
            .items_center()
            .rounded(px(6.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.primary)
            .shadow_md()
            .text_xs()
            .text_color(theme.foreground)
            .child(Icon::new(icon).size_3p5().text_color(if self.is_table {
                theme.primary
            } else {
                theme.muted_foreground
            }))
            .child(self.title.clone())
    }
}

struct QuerynWorkspace {
    focus_handle: FocusHandle,
    storage: Arc<LocalStorage>,
    settings: AppSettings,
    connections: Vec<ConnectionConfig>,
    active_connections: HashMap<Uuid, Arc<dyn DbConnection>>,
    active_databases: HashMap<Uuid, (String, Arc<dyn DbConnection>)>,
    connecting_ids: HashMap<Uuid, bool>,
    selected_connection_id: Option<Uuid>,
    schema_browser: Entity<SchemaBrowserView>,
    history_panel: Entity<HistoryPanelView>,
    saved_queries_panel: Entity<SavedQueriesPanelView>,
    settings_page: Entity<SettingsPageView>,
    erd_view: Entity<ErdView>,
    show_history: bool,
    show_saved_queries: bool,
    show_settings: bool,
    show_erd: bool,
    tabs: Vec<Entity<QueryTab>>,
    tab_subscriptions: HashMap<Uuid, Subscription>,
    active_tab_index: usize,
    tab_bar_scroll: ScrollHandle,
    next_tab_number: usize,
    renaming_tab: Option<(Uuid, Entity<InputState>)>,
    _rename_sub: Option<Subscription>,
    quick_search: Option<Entity<QuickSearchModal>>,
    _quick_search_sub: Option<Subscription>,
    _schema_sub: Subscription,
    _history_sub: Subscription,
    _saved_queries_sub: Subscription,
    _settings_sub: Subscription,
    _erd_sub: Subscription,
    status_message: String,
    status_is_error: bool,
    /// Dev-only: connection to re-establish once saved connections have loaded after a restart.
    #[cfg(debug_assertions)]
    pending_reconnect: Option<Uuid>,
}

fn env_badge_color(env: ConnectionEnvironment, theme: &Theme) -> Option<Hsla> {
    match env {
        ConnectionEnvironment::None => None,
        ConnectionEnvironment::Local => Some(theme.success),
        ConnectionEnvironment::Development => Some(theme.info),
        ConnectionEnvironment::Staging => Some(theme.warning),
        ConnectionEnvironment::Production => Some(theme.danger),
    }
}

fn push_toast(kind: ToastKind, title: String, message: String, window: &mut Window, cx: &mut App) {
    let note = match kind {
        ToastKind::Success => Notification::success(message).title(title),
        ToastKind::Error => Notification::error(message).title(title),
        ToastKind::Info => Notification::info(message).title(title),
    }
    .placement(Anchor::BottomRight);
    window.push_notification(note, cx);
}

fn apply_theme_preference(pref: ThemePreference, window: &mut Window, cx: &mut App) {
    match pref {
        ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
    }
    Theme::global_mut(cx).notification.placement = Anchor::BottomRight;
}

impl QuerynWorkspace {
    fn new(
        storage: Arc<LocalStorage>,
        initial_settings: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        apply_theme_preference(initial_settings.theme, window, cx);

        let schema_browser = cx.new(|cx| SchemaBrowserView::new(window, cx));
        let schema_sub =
            cx.subscribe_in(
                &schema_browser,
                window,
                |this, _, event, window, cx| match event {
                    SchemaBrowserEvent::DatabaseSelected {
                        connection_id,
                        database,
                        connection,
                    } => {
                        this.active_databases
                            .insert(*connection_id, (database.clone(), connection.clone()));
                        let storage = this.storage.clone();
                        let cid = *connection_id;
                        let db_to_save = database.clone();
                        cx.spawn(async move |_, _| {
                            let _ = runtime::run_blocking(move || {
                                storage.set_last_database(cid, &db_to_save)
                            })
                            .await;
                        })
                        .detach();
                        if this.selected_connection_id == Some(*connection_id) {
                            this.bind_active_tab_connection(cx);
                            this.set_status(format!("Switched database to '{database}'"), cx);
                        }
                    }
                    SchemaBrowserEvent::OpenTable {
                        connection_id,
                        database,
                        connection,
                        schema,
                        table,
                    } => {
                        this.show_settings = false;
                        this.open_table_tab(
                            *connection_id,
                            database.clone(),
                            connection.clone(),
                            schema.clone(),
                            table.clone(),
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::OpenSqlTab {
                        connection_id,
                        database,
                        connection,
                        title,
                        sql,
                        auto_run,
                    } => {
                        this.show_settings = false;
                        this.open_sql_tab_for_db(
                            *connection_id,
                            database.clone(),
                            connection.clone(),
                            title.clone(),
                            sql.clone(),
                            *auto_run,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::ExportTable {
                        connection,
                        schema,
                        table,
                        format,
                    } => {
                        this.export_table_direct(
                            connection.clone(),
                            schema.clone(),
                            table.clone(),
                            *format,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::ConfirmDestructiveDdl {
                        connection,
                        kind,
                        refresh_after,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                            ToastKind::Error,
                            "Read-Only Connection".into(),
                            "DDL and destructive operations are blocked on read-only connections."
                                .into(),
                            window,
                            cx,
                        );
                            return;
                        }
                        this.confirm_and_run_destructive_ddl(
                            connection.clone(),
                            kind.clone(),
                            *refresh_after,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::ViewErd {
                        connection,
                        database,
                        schema,
                        focus_table,
                    } => {
                        this.show_settings = false;
                        this.show_erd = true;
                        this.erd_view.update(cx, |erd, cx| {
                            erd.load_erd(
                                connection.clone(),
                                database.clone(),
                                schema.clone(),
                                focus_table.clone(),
                                cx,
                            );
                        });
                        cx.notify();
                    }
                    SchemaBrowserEvent::ViewDdl {
                        connection_id,
                        database,
                        connection,
                        kind,
                        schema,
                        name,
                    } => {
                        let cid = *connection_id;
                        let db = database.clone();
                        let pg = connection.clone();
                        let kind = kind.clone();
                        let schema = schema.clone();
                        let name = name.clone();
                        let window_handle = window.window_handle();
                        this.set_status(format!("Loading DDL for {schema}.{name}…"), cx);
                        cx.spawn(async move |this, cx| {
                            let pg_task = pg.clone();
                            let kind_task = kind.clone();
                            let schema_task = schema.clone();
                            let name_task = name.clone();
                            let res = runtime::run_on_tokio(async move {
                                pg_task
                                    .get_object_ddl(&kind_task, &schema_task, &name_task)
                                    .await
                            })
                            .await;
                            let _ = window_handle.update(cx, |_, window, cx| {
                                let _ = this.update(cx, |ws, cx| match res {
                                    Ok(ddl) => {
                                        ws.show_settings = false;
                                        ws.show_erd = false;
                                        ws.open_sql_tab_for_db(
                                            cid,
                                            db.clone(),
                                            pg.clone(),
                                            format!("DDL: {name}"),
                                            ddl,
                                            false,
                                            window,
                                            cx,
                                        );
                                        ws.set_status(
                                            format!("Loaded DDL for {schema}.{name}"),
                                            cx,
                                        );
                                    }
                                    Err(err) => {
                                        push_toast(
                                            ToastKind::Error,
                                            "Load DDL Failed".into(),
                                            err.clone(),
                                            window,
                                            cx,
                                        );
                                        ws.set_error(format!("Load DDL failed: {err}"), cx);
                                    }
                                });
                            });
                        })
                        .detach();
                    }
                    SchemaBrowserEvent::RunSimpleDdl {
                        connection,
                        title,
                        sql,
                        refresh_after,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "DDL operations are blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let pg = connection.clone();
                        let title = title.clone();
                        let sql = sql.clone();
                        let refresh_after = *refresh_after;
                        let window_handle = window.window_handle();
                        this.set_status(format!("Executing: {sql}"), cx);
                        cx.spawn(async move |this, cx| {
                            let sql_exec = sql.clone();
                            let res = runtime::run_on_tokio(async move {
                                pg.execute_batch(&sql_exec).await.map_err(|e| e.to_string())
                            })
                            .await;
                            let _ = window_handle.update(cx, |_, window, cx| {
                                let _ = this.update(cx, |ws, cx| match res {
                                    Ok(()) => {
                                        push_toast(
                                            ToastKind::Success,
                                            title.clone(),
                                            sql.clone(),
                                            window,
                                            cx,
                                        );
                                        ws.set_status(format!("{title}: {sql}"), cx);
                                        if refresh_after {
                                            ws.schema_browser.update(cx, |sb, cx| sb.refresh(cx));
                                        }
                                    }
                                    Err(err) => {
                                        push_toast(
                                            ToastKind::Error,
                                            "SQL Failed".into(),
                                            err.clone(),
                                            window,
                                            cx,
                                        );
                                        ws.set_error(format!("SQL failed: {err}"), cx);
                                    }
                                });
                            });
                        })
                        .detach();
                    }
                    SchemaBrowserEvent::CreateTableRequested {
                        connection_id,
                        database,
                        connection,
                        schema,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Creating tables is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let ws_entity = cx.entity().downgrade();
                        let ws_for_err = ws_entity.clone();
                        let ws_for_sql = ws_entity.clone();
                        let conn_id = *connection_id;
                        let db_for_sql = database.clone();
                        let pg_for_sql = connection.clone();

                        open_create_table_dialog(
                            connection.clone(),
                            database.clone(),
                            schema.clone(),
                            Rc::new(move |qualified, window, cx| {
                                push_toast(
                                    ToastKind::Success,
                                    "Table Created".into(),
                                    format!("Created table {qualified}"),
                                    window,
                                    cx,
                                );
                                if let Some(ws) = ws_entity.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.set_status(format!("Created table {qualified}"), cx);
                                        ws.schema_browser.update(cx, |sb, cx| sb.refresh(cx));
                                    });
                                }
                            }),
                            Rc::new(move |err, window, cx| {
                                push_toast(
                                    ToastKind::Error,
                                    "Create Table Failed".into(),
                                    err.clone(),
                                    window,
                                    cx,
                                );
                                if let Some(ws) = ws_for_err.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.set_error(format!("Create table failed: {err}"), cx);
                                    });
                                }
                            }),
                            Rc::new(move |title, sql, window, cx| {
                                if let Some(ws) = ws_for_sql.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.show_settings = false;
                                        ws.show_erd = false;
                                        ws.open_sql_tab_for_db(
                                            conn_id,
                                            db_for_sql.clone(),
                                            pg_for_sql.clone(),
                                            title,
                                            sql,
                                            false,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::CreateDatabaseRequested { connection } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Creating databases is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let (on_ok, on_err) = this.make_ddl_callbacks(cx);
                        open_create_database_dialog(connection.clone(), on_ok, on_err, window, cx);
                    }
                    SchemaBrowserEvent::CreateSchemaRequested {
                        connection,
                        database,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Creating schemas is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let (on_ok, on_err) = this.make_ddl_callbacks(cx);
                        open_create_schema_dialog(
                            connection.clone(),
                            database.clone(),
                            on_ok,
                            on_err,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::RenameTableRequested {
                        connection,
                        schema,
                        table,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Renaming tables is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let (on_ok, on_err) = this.make_ddl_callbacks(cx);
                        open_rename_table_dialog(
                            connection.clone(),
                            schema.clone(),
                            table.clone(),
                            on_ok,
                            on_err,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::DuplicateTableRequested {
                        connection,
                        schema,
                        table,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Duplicating tables is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let (on_ok, on_err) = this.make_ddl_callbacks(cx);
                        open_duplicate_table_dialog(
                            connection.clone(),
                            schema.clone(),
                            table.clone(),
                            on_ok,
                            on_err,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::AlterTableRequested {
                        connection,
                        schema,
                        table,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Altering tables is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let (on_ok, on_err) = this.make_ddl_callbacks(cx);
                        open_alter_table_dialog(
                            connection.clone(),
                            schema.clone(),
                            table.clone(),
                            on_ok,
                            on_err,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::CreateIndexRequested {
                        connection,
                        schema,
                        table,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Creating indexes is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        let (on_ok, on_err) = this.make_ddl_callbacks(cx);
                        open_create_index_dialog(
                            connection.clone(),
                            schema.clone(),
                            table.clone(),
                            on_ok,
                            on_err,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::BackupDatabase {
                        connection,
                        database,
                    } => {
                        this.backup_database(connection.clone(), database.clone(), window, cx);
                    }
                    SchemaBrowserEvent::RestoreDatabase {
                        connection,
                        database,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Restoring databases is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        this.restore_database(connection.clone(), database.clone(), window, cx);
                    }
                    SchemaBrowserEvent::ExportDatabase {
                        connection,
                        database,
                        format,
                    } => {
                        this.export_database_data(
                            connection.clone(),
                            database.clone(),
                            *format,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::DropDatabaseRequested {
                        connection_id,
                        connection,
                        database,
                        force,
                    } => {
                        if connection.config().read_only {
                            push_toast(
                                ToastKind::Error,
                                "Read-Only Connection".into(),
                                "Dropping databases is blocked on read-only connections.".into(),
                                window,
                                cx,
                            );
                            return;
                        }
                        this.confirm_and_drop_database(
                            *connection_id,
                            connection.clone(),
                            database.clone(),
                            *force,
                            window,
                            cx,
                        );
                    }
                    SchemaBrowserEvent::Error(msg) => {
                        push_toast(
                            ToastKind::Error,
                            "Schema Error".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                        this.set_error(msg.clone(), cx);
                    }
                },
            );

        let history_panel = cx.new(|cx| HistoryPanelView::new(window, cx));
        let history_sub = cx.subscribe_in(
            &history_panel,
            window,
            |this, _, event: &HistoryPanelEvent, window, cx| match event {
                HistoryPanelEvent::LoadSql(sql) => {
                    this.show_settings = false;
                    if let Some(tab) = this.tabs.get(this.active_tab_index).cloned() {
                        tab.update(cx, |t, cx| t.set_sql(sql.clone(), window, cx));
                    }
                }
                HistoryPanelEvent::ClearRequested => {
                    this.clear_history(cx);
                }
                HistoryPanelEvent::CloseRequested => {
                    this.show_history = false;
                    cx.notify();
                }
            },
        );

        let saved_queries_panel = cx.new(|cx| SavedQueriesPanelView::new(window, cx));
        let saved_queries_sub = cx.subscribe_in(
            &saved_queries_panel,
            window,
            |this, _, event: &SavedQueriesPanelEvent, window, cx| match event {
                SavedQueriesPanelEvent::LoadQuery { name, sql } => {
                    this.show_settings = false;
                    this.show_erd = false;
                    this.add_query_tab(Some(name.clone()), Some(sql.clone()), window, cx);
                }
                SavedQueriesPanelEvent::DeleteRequested(id) => {
                    this.delete_saved_query(*id, cx);
                }
                SavedQueriesPanelEvent::CloseRequested => {
                    this.show_saved_queries = false;
                    cx.notify();
                }
            },
        );

        let settings_page =
            cx.new(|cx| SettingsPageView::new(initial_settings.clone(), window, cx));
        let settings_sub = cx.subscribe_in(
            &settings_page,
            window,
            |this, _, event: &SettingsPageEvent, window, cx| match event {
                SettingsPageEvent::Changed(new_settings) => {
                    this.apply_and_save_settings(new_settings.clone(), window, cx);
                }
                SettingsPageEvent::CloseRequested => {
                    this.show_settings = false;
                    cx.notify();
                }
            },
        );

        let erd_view = cx.new(ErdView::new);
        let erd_sub = cx.subscribe(&erd_view, |this, _, event: &ErdViewEvent, cx| match event {
            ErdViewEvent::CloseRequested => {
                this.show_erd = false;
                cx.notify();
            }
        });

        let focus_handle = cx.focus_handle();
        let mut workspace = Self {
            focus_handle: focus_handle.clone(),
            storage,
            settings: initial_settings,
            connections: Vec::new(),
            active_connections: HashMap::new(),
            active_databases: HashMap::new(),
            connecting_ids: HashMap::new(),
            selected_connection_id: None,
            schema_browser,
            history_panel,
            saved_queries_panel,
            settings_page,
            erd_view,
            show_history: false,
            show_saved_queries: false,
            show_settings: false,
            show_erd: false,
            tabs: Vec::new(),
            tab_subscriptions: HashMap::new(),
            active_tab_index: 0,
            tab_bar_scroll: ScrollHandle::new(),
            next_tab_number: 1,
            renaming_tab: None,
            _rename_sub: None,
            quick_search: None,
            _quick_search_sub: None,
            _schema_sub: schema_sub,
            _history_sub: history_sub,
            _saved_queries_sub: saved_queries_sub,
            _settings_sub: settings_sub,
            _erd_sub: erd_sub,
            status_message: "Ready".into(),
            status_is_error: false,
            #[cfg(debug_assertions)]
            pending_reconnect: None,
        };

        #[cfg(debug_assertions)]
        let restored = workspace.restore_dev_state(window, cx);
        #[cfg(not(debug_assertions))]
        let restored = false;
        if !restored {
            workspace.add_query_tab(None, None, window, cx);
        }
        workspace.reload_connections(cx);
        workspace.reload_history(cx);
        workspace.reload_saved_queries(cx);
        #[cfg(debug_assertions)]
        workspace.start_dev_state_autosave(cx);
        window.focus(&focus_handle, cx);
        workspace
    }

    /// Dev-only: capture the current navigation/UI state.
    #[cfg(debug_assertions)]
    fn capture_dev_state(&self, cx: &App) -> dev_state::DevUiState {
        dev_state::DevUiState {
            show_settings: self.show_settings,
            show_history: self.show_history,
            selected_connection_id: self.selected_connection_id,
            active_tab_index: self.active_tab_index,
            tabs: self
                .tabs
                .iter()
                .map(|tab| {
                    let tab = tab.read(cx);
                    dev_state::DevTabState {
                        title: tab.title.clone(),
                        sql: tab.editor_state.read(cx).value().to_string(),
                    }
                })
                .collect(),
        }
    }

    /// Dev-only: restore the UI state saved by the previous run. Returns `true` if tabs were restored.
    #[cfg(debug_assertions)]
    fn restore_dev_state(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(state) = dev_state::load() else {
            return false;
        };
        if state.tabs.is_empty() {
            return false;
        }
        for tab in &state.tabs {
            self.add_query_tab(Some(tab.title.clone()), Some(tab.sql.clone()), window, cx);
        }
        self.next_tab_number = state
            .tabs
            .iter()
            .filter_map(|t| t.title.strip_prefix("Query ")?.parse::<usize>().ok())
            .max()
            .map_or(self.tabs.len() + 1, |n| n + 1);
        self.active_tab_index = state
            .active_tab_index
            .min(self.tabs.len().saturating_sub(1));
        self.show_settings = state.show_settings;
        self.show_history = state.show_history;
        self.pending_reconnect = state.selected_connection_id;
        true
    }

    /// Dev-only: poll the UI state and persist it whenever it changes (cheap string compare).
    #[cfg(debug_assertions)]
    fn start_dev_state_autosave(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(400))
                    .await;
                let Ok(state) = this.update(cx, |ws, cx| ws.capture_dev_state(cx)) else {
                    break;
                };
                dev_state::save_if_changed(&state);
            }
        })
        .detach();
    }

    fn apply_and_save_settings(
        &mut self,
        new_settings: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings = new_settings.clone();
        apply_theme_preference(self.settings.theme, window, cx);
        self.settings_page.update(cx, |page, cx| {
            page.set_settings(self.settings.clone(), window, cx)
        });
        for tab in &self.tabs {
            tab.update(cx, |t, cx| t.apply_settings(&self.settings, window, cx));
        }

        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || storage.save_settings(&new_settings)).await;
            if let Err(err) = res {
                let _ = this.update(cx, |ws, cx| {
                    ws.set_error(format!("Failed to save settings: {err}"), cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn toggle_light_dark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = if cx.theme().is_dark() {
            ThemePreference::Light
        } else {
            ThemePreference::Dark
        };
        let mut updated = self.settings.clone();
        updated.theme = next;
        self.apply_and_save_settings(updated, window, cx);
    }

    #[allow(clippy::type_complexity)]
    fn active_connection_info(
        &self,
    ) -> (
        Option<Uuid>,
        Option<String>,
        Option<String>,
        Option<Arc<dyn DbConnection>>,
    ) {
        let Some(id) = self.selected_connection_id else {
            return (None, None, None, None);
        };
        let name = self
            .connections
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.clone());
        if let Some((db, conn)) = self.active_databases.get(&id) {
            return (Some(id), name, Some(db.clone()), Some(conn.clone()));
        }
        let conn = self.active_connections.get(&id).cloned();
        let db = conn.as_ref().map(|c| c.database_name().to_string());
        (Some(id), name, db, conn)
    }

    fn add_query_tab(
        &mut self,
        title: Option<String>,
        initial_sql: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QueryTab> {
        let title = title.unwrap_or_else(|| {
            let n = self.next_tab_number;
            self.next_tab_number += 1;
            format!("Query {n}")
        });
        let sql = initial_sql.unwrap_or_default();
        let (conn_id, conn_name, db_name, conn) = self.active_connection_info();
        let binding = TabConnectionBinding {
            id: conn_id,
            name: conn_name,
            database: db_name,
            connection: conn,
        };
        let sb_weak = self.schema_browser.downgrade();

        let tab = cx.new(|cx| {
            let mut t = QueryTab::new(title, sql, binding, sb_weak, window, cx);
            t.apply_settings(&self.settings, window, cx);
            t
        });
        let tab_id = tab.read(cx).id;
        let sub = cx.subscribe_in(
            &tab,
            window,
            |this, tab_entity, event: &QueryTabEvent, window, cx| match event {
                QueryTabEvent::QueryFinished {
                    connection_id,
                    connection_name,
                    sql,
                    duration_ms,
                    status,
                    row_count,
                    error_message,
                } => {
                    let entry = QueryHistoryEntry {
                        id: Uuid::new_v4(),
                        connection_id: *connection_id,
                        connection_name: connection_name.clone(),
                        sql: sql.clone(),
                        executed_at: Utc::now(),
                        duration_ms: *duration_ms,
                        status: status.clone(),
                        row_count: *row_count,
                        error_message: error_message.clone(),
                    };
                    this.record_history(entry, cx);

                    if let Some(err) = error_message {
                        push_toast(
                            ToastKind::Error,
                            "Query Failed".into(),
                            err.clone(),
                            window,
                            cx,
                        );
                        this.set_error(format!("Query failed: {err}"), cx);
                    } else {
                        let rows = row_count.unwrap_or(0);
                        push_toast(
                            ToastKind::Success,
                            "Query Succeeded".into(),
                            format!("{rows} row(s) in {duration_ms} ms"),
                            window,
                            cx,
                        );
                        this.set_status(
                            format!("Query {status}: {rows} row(s) in {duration_ms} ms"),
                            cx,
                        );
                        let is_ddl = tab_entity
                            .read(cx)
                            .connection
                            .as_ref()
                            .is_some_and(|c| c.is_ddl_statement(sql));
                        if is_ddl {
                            this.schema_browser.update(cx, |sb, cx| sb.refresh(cx));
                        }
                    }
                }
                QueryTabEvent::ExportRequested { format } => {
                    this.export_tab_results(tab_entity.clone(), *format, window, cx);
                }
                QueryTabEvent::Notify {
                    kind,
                    title,
                    message,
                } => {
                    push_toast(*kind, title.clone(), message.clone(), window, cx);
                    if *kind == ToastKind::Error {
                        this.set_error(format!("{title}: {message}"), cx);
                    } else {
                        this.set_status(format!("{title}: {message}"), cx);
                    }
                }
                QueryTabEvent::ConfirmUnsafeQuery { reason, sql } => {
                    let tab_for_ok = tab_entity.clone();
                    let sql_for_ok = sql.clone();
                    let preview = if sql.len() > 240 {
                        format!("{}…", &sql[..sql.floor_char_boundary(240)])
                    } else {
                        sql.clone()
                    };
                    let desc = format!("{reason}\n\n{preview}");
                    window.open_alert_dialog(cx, move |alert, _, _| {
                        let tab_for_ok = tab_for_ok.clone();
                        let sql_for_ok = sql_for_ok.clone();
                        alert
                            .confirm()
                            .title("Confirm Mutation Without WHERE")
                            .description(desc.clone())
                            .ok_text("Execute Anyway")
                            .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                            .on_ok(move |_, _, cx| {
                                tab_for_ok.update(cx, |tab, cx| {
                                    tab.execute_sql_confirmed(sql_for_ok.clone(), cx);
                                });
                                true
                            })
                    });
                }
                QueryTabEvent::SaveQueryRequested { default_name, sql } => {
                    if sql.trim().is_empty() {
                        push_toast(
                            ToastKind::Info,
                            "Nothing to Save".into(),
                            "Write a SQL query before saving.".into(),
                            window,
                            cx,
                        );
                        return;
                    }
                    let ws_weak = cx.entity().downgrade();
                    open_save_query_dialog(
                        default_name.clone(),
                        sql.clone(),
                        Rc::new(move |saved: SavedQuery, window, cx| {
                            if let Some(ws) = ws_weak.upgrade() {
                                ws.update(cx, |ws, cx| {
                                    ws.save_query(saved, window, cx);
                                });
                            }
                        }),
                        window,
                        cx,
                    );
                }
            },
        );
        self.tab_subscriptions.insert(tab_id, sub);
        self.tabs.push(tab.clone());
        self.active_tab_index = self.tabs.len().saturating_sub(1);
        self.tab_bar_scroll.scroll_to_item(self.active_tab_index);
        cx.notify();
        tab
    }

    #[allow(clippy::too_many_arguments)]
    fn open_table_tab(
        &mut self,
        conn_id: Uuid,
        database: String,
        conn: Arc<dyn DbConnection>,
        schema: String,
        table: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conn_name = self
            .connections
            .iter()
            .find(|c| c.id == conn_id)
            .map(|c| c.name.clone());

        let tab = self.add_query_tab(
            Some(format!("{database}.{schema}.{table}")),
            None,
            window,
            cx,
        );
        tab.update(cx, |t, cx| {
            t.set_connection(Some(conn_id), conn_name, Some(database), Some(conn), cx);
            t.enable_table_viewer(schema, table, window, cx);
        });
    }

    fn close_quick_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_search = None;
        self._quick_search_sub = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn jump_to_table(
        &mut self,
        entry: QuickSearchEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_quick_search(window, cx);
        self.show_settings = false;
        self.show_erd = false;

        // Reuse an already-open Table Viewer tab for the exact same relation if present.
        if let Some(existing_ix) = self.tabs.iter().position(|tab| {
            let t = tab.read(cx);
            t.connection_id == Some(entry.connection_id)
                && t.database_name.as_deref() == Some(entry.database.as_str())
                && t.table_viewer.as_ref().is_some_and(|tv| {
                    tv.schema.eq_ignore_ascii_case(&entry.schema)
                        && tv.table.eq_ignore_ascii_case(&entry.name)
                })
        }) {
            self.active_tab_index = existing_ix;
            self.tab_bar_scroll.scroll_to_item(existing_ix);
            self.set_status(format!("Jumped to {}.{}", entry.schema, entry.name), cx);
            cx.notify();
            return;
        }

        self.set_status(format!("Opening {}.{}…", entry.schema, entry.name), cx);
        self.open_table_tab(
            entry.connection_id,
            entry.database,
            entry.connection,
            entry.schema,
            entry.name,
            window,
            cx,
        );
    }

    fn open_quick_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_search.is_some() {
            self.close_quick_search(window, cx);
            return;
        }

        let active_conn_id = self.selected_connection_id;
        let active_db_name = active_conn_id.and_then(|cid| {
            self.active_databases
                .get(&cid)
                .map(|(db, _)| db.clone())
                .or_else(|| {
                    self.active_connections
                        .get(&cid)
                        .map(|c| c.database_name().to_string())
                })
        });

        let conn_names: HashMap<Uuid, String> = self
            .connections
            .iter()
            .map(|c| (c.id, c.name.clone()))
            .collect();

        // 1. Collect everything already cached in SchemaBrowserView.
        let cached = self
            .schema_browser
            .read(cx)
            .cached_relations_for_quick_search();
        let mut cached_dbs: std::collections::HashSet<(Uuid, String)> =
            std::collections::HashSet::new();
        let mut entries: Vec<QuickSearchEntry> = Vec::with_capacity(cached.len());
        for (cid, db, conn, obj) in cached {
            cached_dbs.insert((cid, db.clone()));
            let is_active_context =
                active_conn_id == Some(cid) && active_db_name.as_deref() == Some(db.as_str());
            let connection_name = conn_names
                .get(&cid)
                .cloned()
                .unwrap_or_else(|| conn.config().name.clone());
            entries.push(QuickSearchEntry {
                connection_id: cid,
                connection_name,
                database: db,
                connection: conn,
                schema: obj.schema,
                name: obj.name,
                kind: obj.kind,
                estimated_rows: obj.estimated_rows,
                is_active_context,
            });
        }

        // 2. Identify connected databases whose tables haven't been indexed yet.
        let mut uncached_targets: Vec<(Uuid, String, String, Arc<dyn DbConnection>)> = Vec::new();
        for (&cid, (db, conn)) in &self.active_databases {
            if !cached_dbs.contains(&(cid, db.clone())) {
                let cname = conn_names
                    .get(&cid)
                    .cloned()
                    .unwrap_or_else(|| conn.config().name.clone());
                uncached_targets.push((cid, cname, db.clone(), conn.clone()));
            }
        }
        for (&cid, conn) in &self.active_connections {
            let db = conn.database_name().to_string();
            let already_queued = uncached_targets
                .iter()
                .any(|(id, _, d, _)| *id == cid && *d == db);
            if !db.is_empty() && !cached_dbs.contains(&(cid, db.clone())) && !already_queued {
                let cname = conn_names
                    .get(&cid)
                    .cloned()
                    .unwrap_or_else(|| conn.config().name.clone());
                uncached_targets.push((cid, cname, db, conn.clone()));
            }
        }

        let has_connections = !self.active_connections.is_empty() || !entries.is_empty();
        let is_loading = !uncached_targets.is_empty();

        let modal =
            cx.new(|cx| QuickSearchModal::new(entries, is_loading, has_connections, window, cx));
        let sub = cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &QuickSearchEvent, window, cx| match event {
                QuickSearchEvent::Select(entry) => {
                    this.jump_to_table(entry.clone(), window, cx);
                }
                QuickSearchEvent::Close => {
                    this.close_quick_search(window, cx);
                }
            },
        );
        self.quick_search = Some(modal.clone());
        self._quick_search_sub = Some(sub);
        cx.notify();

        if uncached_targets.is_empty() {
            return;
        }

        // 3. Background-index uncached connected databases and stream results into the modal.
        let modal_weak = modal.downgrade();
        cx.spawn(async move |this, cx| {
            let total_targets = uncached_targets.len();
            for (idx, (cid, cname, db, conn)) in uncached_targets.into_iter().enumerate() {
                let conn_task = conn.clone();
                let fetched = runtime::run_on_tokio(async move {
                    let schemas = conn_task.list_schemas().await?;
                    let mut grouped: Vec<(String, ObjectKind, Vec<queryn_core::DbObjectInfo>)> =
                        Vec::new();
                    for schema in schemas {
                        for kind in [
                            ObjectKind::Table,
                            ObjectKind::View,
                            ObjectKind::MaterializedView,
                        ] {
                            if let Ok(objs) = conn_task.list_objects(&schema.name, kind).await
                                && !objs.is_empty()
                            {
                                grouped.push((schema.name.clone(), kind, objs));
                            }
                        }
                    }
                    Ok::<_, anyhow::Error>(grouped)
                })
                .await;

                let still_loading = idx + 1 < total_targets;
                let mut new_entries = Vec::new();
                if let Ok(grouped) = fetched {
                    let is_active_context = active_conn_id == Some(cid)
                        && active_db_name.as_deref() == Some(db.as_str());
                    for (schema, kind, objs) in grouped {
                        for obj in &objs {
                            new_entries.push(QuickSearchEntry {
                                connection_id: cid,
                                connection_name: cname.clone(),
                                database: db.clone(),
                                connection: conn.clone(),
                                schema: obj.schema.clone(),
                                name: obj.name.clone(),
                                kind: obj.kind,
                                estimated_rows: obj.estimated_rows,
                                is_active_context,
                            });
                        }
                        let db_c = db.clone();
                        let conn_c = conn.clone();
                        let _ = this.update(cx, |ws, cx| {
                            ws.schema_browser.update(cx, |sb, _| {
                                sb.cache_objects(cid, &db_c, conn_c, schema, kind, objs);
                            });
                        });
                    }
                }

                if let Some(modal) = modal_weak.upgrade() {
                    modal.update(cx, |m, cx| {
                        m.merge_entries(new_entries, still_loading, cx);
                    });
                } else {
                    break;
                }
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn open_sql_tab_for_db(
        &mut self,
        conn_id: Uuid,
        database: String,
        conn: Arc<dyn DbConnection>,
        title: String,
        sql: String,
        auto_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conn_name = self
            .connections
            .iter()
            .find(|c| c.id == conn_id)
            .map(|c| c.name.clone());

        let tab = self.add_query_tab(Some(title), Some(sql.clone()), window, cx);
        tab.update(cx, |t, cx| {
            t.set_connection(Some(conn_id), conn_name, Some(database), Some(conn), cx);
            if auto_run && !sql.trim().is_empty() {
                t.execute_sql(sql, cx);
            }
        });
    }

    fn export_table_direct(
        &mut self,
        conn: Arc<dyn DbConnection>,
        schema: String,
        table: String,
        format: ExportFormat,
        cx: &mut Context<Self>,
    ) {
        let ext = match format {
            ExportFormat::Csv => "csv",
            ExportFormat::Json => "json",
        };
        let default_name = format!("{table}.{ext}");
        let default_dir = platform::default_user_dir();
        let q_schema = format!("\"{}\"", schema.replace('"', "\"\""));
        let q_table = format!("\"{}\"", table.replace('"', "\"\""));
        let sql = format!("SELECT * FROM {q_schema}.{q_table}");

        let path_rx = cx.prompt_for_new_path(&default_dir, Some(&default_name));
        self.set_status(
            format!("Select destination to export {schema}.{table}…"),
            cx,
        );

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path_rx.await else {
                return;
            };
            let _ = this.update(cx, |ws, cx| {
                ws.set_status(
                    format!("Exporting {schema}.{table} to {}…", path.display()),
                    cx,
                );
            });
            let path_for_task = path.clone();
            let result = runtime::run_on_tokio(async move {
                match format {
                    ExportFormat::Csv => conn.export_query_to_csv(&sql, &path_for_task).await,
                    ExportFormat::Json => conn.export_query_to_json(&sql, &path_for_task).await,
                }
            })
            .await;

            let _ = this.update(cx, |ws, cx| match result {
                Ok(count) => {
                    ws.set_status(
                        format!(
                            "Exported {count} row(s) from {schema}.{table} to {}",
                            path.display()
                        ),
                        cx,
                    );
                }
                Err(err) => {
                    ws.set_error(format!("Export failed: {err}"), cx);
                }
            });
        })
        .detach();
    }

    fn backup_database(
        &mut self,
        conn: Arc<dyn DbConnection>,
        database: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_name = format!("{database}.sql");
        let default_dir = platform::default_user_dir();
        let path_rx = cx.prompt_for_new_path(&default_dir, Some(&default_name));
        let window_handle = window.window_handle();
        let pg_bin_dir = self.settings.pg_bin_dir.clone();
        self.set_status(format!("Select backup destination for '{database}'…"), cx);

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path_rx.await else {
                return;
            };
            let _ = this.update(cx, |ws, cx| {
                ws.set_status(
                    format!("Backing up '{database}' to {}…", path.display()),
                    cx,
                );
            });
            let db_for_task = database.clone();
            let path_for_task = path.clone();
            let res = runtime::run_on_tokio(async move {
                conn.backup_database(&db_for_task, &path_for_task, pg_bin_dir.as_deref())
                    .await
            })
            .await;

            match res {
                Ok(None) => {
                    let msg = format!("Backed up '{database}' via pg_dump to {}", path.display());
                    let _ = window_handle.update(cx, |_, window, cx| {
                        push_toast(
                            ToastKind::Success,
                            "Backup Complete".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                    });
                    let _ = this.update(cx, |ws, cx| ws.set_status(msg, cx));
                }
                Ok(Some(report)) => {
                    let msg = format!(
                        "pg_dump not found — exported {} table(s), {} row(s), {} index(es) to {} using pure-Rust SQL fallback (functions, triggers, and views are not included).",
                        report.tables,
                        report.rows,
                        report.indexes,
                        path.display()
                    );
                    let _ = window_handle.update(cx, |_, window, cx| {
                        push_toast(
                            ToastKind::Info,
                            "Backup Complete (SQL Fallback)".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                    });
                    let _ = this.update(cx, |ws, cx| ws.set_status(msg, cx));
                }
                Err(msg) => {
                    let _ = window_handle.update(cx, |_, window, cx| {
                        push_toast(
                            ToastKind::Error,
                            "Backup Failed".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                    });
                    let _ = this.update(cx, |ws, cx| {
                        ws.set_error(format!("Backup failed: {msg}"), cx);
                    });
                }
            }
        })
        .detach();
    }

    fn restore_database(
        &mut self,
        conn: Arc<dyn DbConnection>,
        database: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                format!("Select .sql or .dump backup to restore into '{database}'").into(),
            ),
        });
        let window_handle = window.window_handle();
        self.set_status(
            format!("Select backup file to restore into '{database}'…"),
            cx,
        );

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = path_rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };

            let ws_weak = this.clone();
            let _ = window_handle.update(cx, |_, window, cx| {
                let db_for_ok = database.clone();
                let path_for_ok = path.clone();
                let conn_for_ok = conn.clone();
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let ws_weak = ws_weak.clone();
                    let db_for_ok = db_for_ok.clone();
                    let path_for_ok = path_for_ok.clone();
                    let conn_for_ok = conn_for_ok.clone();
                    alert
                        .confirm()
                        .title(format!("Restore Database '{db_for_ok}'"))
                        .description(format!(
                            "Restore {} into database '{db_for_ok}'? Existing objects may be overwritten.",
                            path_for_ok.display()
                        ))
                        .ok_text("Restore")
                        .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                        .on_ok(move |_, window, cx| {
                            let wh = window.window_handle();
                            let db = db_for_ok.clone();
                            let p = path_for_ok.clone();
                            let c = conn_for_ok.clone();
                            if let Some(ws) = ws_weak.upgrade() {
                                ws.update(cx, |ws, cx| {
                                    ws.set_status(
                                        format!("Restoring '{}' into '{db}'…", p.display()),
                                        cx,
                                    );
                                    let pg_bin_dir = ws.settings.pg_bin_dir.clone();
                                    cx.spawn(async move |this, cx| {
                                        let db_task = db.clone();
                                        let p_task = p.clone();
                                        let res = runtime::run_on_tokio(async move {
                                            c.restore_database(
                                                &db_task,
                                                &p_task,
                                                pg_bin_dir.as_deref(),
                                            )
                                            .await
                                        })
                                        .await;
                                        match res {
                                            Ok(()) => {
                                                let msg = format!(
                                                    "Restored '{}' into '{db}'",
                                                    p.display()
                                                );
                                                let _ = wh.update(cx, |_, window, cx| {
                                                    push_toast(
                                                        ToastKind::Success,
                                                        "Restore Complete".into(),
                                                        msg.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                                let _ = this.update(cx, |ws, cx| {
                                                    ws.set_status(msg, cx);
                                                    ws.schema_browser
                                                        .update(cx, |sb, cx| sb.refresh(cx));
                                                });
                                            }
                                            Err(msg) => {
                                                let _ = wh.update(cx, |_, window, cx| {
                                                    push_toast(
                                                        ToastKind::Error,
                                                        "Restore Failed".into(),
                                                        msg.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                                let _ = this.update(cx, |ws, cx| {
                                                    ws.set_error(
                                                        format!("Restore failed: {msg}"),
                                                        cx,
                                                    );
                                                });
                                            }
                                        }
                                    })
                                    .detach();
                                });
                            }
                            true
                        })
                });
            });
        })
        .detach();
    }

    fn export_database_data(
        &mut self,
        conn: Arc<dyn DbConnection>,
        database: String,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let as_json = format == ExportFormat::Json;
        let fmt_label = if as_json { "JSON" } else { "CSV" };
        let path_rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                format!("Select folder to export all tables of '{database}' as {fmt_label}").into(),
            ),
        });
        let window_handle = window.window_handle();
        self.set_status(
            format!("Select folder to export '{database}' ({fmt_label})…"),
            cx,
        );

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = path_rx.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |ws, cx| {
                ws.set_status(
                    format!(
                        "Exporting all tables in '{database}' ({fmt_label}) to {}…",
                        dir.display()
                    ),
                    cx,
                );
            });
            let db_task = database.clone();
            let dir_task = dir.clone();
            let res = runtime::run_on_tokio(async move {
                conn.export_database_tables(&db_task, &dir_task, as_json)
                    .await
            })
            .await;

            match res {
                Ok((tables, rows)) => {
                    let msg = format!(
                        "Exported {tables} table(s) ({rows} rows) from '{database}' to {}",
                        dir.display()
                    );
                    let _ = window_handle.update(cx, |_, window, cx| {
                        push_toast(
                            ToastKind::Success,
                            "Database Export Complete".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                    });
                    let _ = this.update(cx, |ws, cx| ws.set_status(msg, cx));
                }
                Err(msg) => {
                    let _ = window_handle.update(cx, |_, window, cx| {
                        push_toast(
                            ToastKind::Error,
                            "Database Export Failed".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                    });
                    let _ = this.update(cx, |ws, cx| {
                        ws.set_error(format!("Database export failed: {msg}"), cx);
                    });
                }
            }
        })
        .detach();
    }

    fn make_ddl_callbacks(
        &self,
        cx: &Context<Self>,
    ) -> (
        crate::ui::ddl_modals::OnDdlSuccess,
        crate::ui::ddl_modals::OnDdlError,
    ) {
        let ws_ok = cx.entity().downgrade();
        let ws_err = ws_ok.clone();
        let on_ok: crate::ui::ddl_modals::OnDdlSuccess = Rc::new(move |msg, window, cx| {
            push_toast(
                ToastKind::Success,
                "DDL Executed".into(),
                msg.clone(),
                window,
                cx,
            );
            if let Some(ws) = ws_ok.upgrade() {
                ws.update(cx, |ws, cx| {
                    ws.set_status(msg, cx);
                    ws.schema_browser.update(cx, |sb, cx| sb.refresh(cx));
                });
            }
        });
        let on_err: crate::ui::ddl_modals::OnDdlError = Rc::new(move |err, window, cx| {
            push_toast(
                ToastKind::Error,
                "DDL Failed".into(),
                err.clone(),
                window,
                cx,
            );
            if let Some(ws) = ws_err.upgrade() {
                ws.update(cx, |ws, cx| {
                    ws.set_error(format!("DDL failed: {err}"), cx);
                });
            }
        });
        (on_ok, on_err)
    }

    fn confirm_and_drop_database(
        &mut self,
        conn_id: Uuid,
        server_conn: Arc<dyn DbConnection>,
        database: String,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.entity().downgrade();
        let kind = DestructiveDdlKind::DropDatabase {
            database: database.clone(),
            force,
        };
        open_ddl_confirm_dialog(
            None,
            kind,
            Rc::new(move |final_sql, window, cx| {
                let window_handle = window.window_handle();
                if let Some(ws) = entity.upgrade() {
                    let server_conn = server_conn.clone();
                    let database = database.clone();
                    ws.update(cx, |ws, cx| {
                        // Release all local cached connections to the target DB (including active_connections
                        // if the server connection itself was opened against that DB).
                        ws.schema_browser.update(cx, |sb, _| {
                            sb.drop_cached_db_connection(conn_id, &database);
                        });
                        if ws
                            .active_databases
                            .get(&conn_id)
                            .is_some_and(|(db, _)| db == &database)
                        {
                            ws.active_databases.remove(&conn_id);
                        }
                        if ws
                            .active_connections
                            .get(&conn_id)
                            .is_some_and(|c| c.database_name() == database)
                        {
                            ws.active_connections.remove(&conn_id);
                        }
                        for tab in &ws.tabs {
                            let matches_db = tab.read(cx).connection_id == Some(conn_id)
                                && tab.read(cx).database_name.as_deref() == Some(database.as_str());
                            if matches_db {
                                tab.update(cx, |t, cx| {
                                    t.set_connection(None, None, None, None, cx);
                                });
                            }
                        }
                        ws.set_status(format!("Dropping database '{database}'…"), cx);

                        cx.spawn(async move |this, cx| {
                            let db_for_exec = database.clone();
                            let res = runtime::run_on_tokio(async move {
                                let admin_conn = if server_conn.database_name() == db_for_exec {
                                    let fallback = if db_for_exec == "postgres" {
                                        "template1"
                                    } else {
                                        "postgres"
                                    };
                                    let replacement =
                                        server_conn.connect_database(fallback).await?;
                                    drop(server_conn);
                                    replacement
                                } else {
                                    server_conn
                                };
                                admin_conn.execute_batch(&final_sql).await?;
                                Ok::<_, queryn_core::QuerynError>(admin_conn)
                            })
                            .await;

                            match res {
                                Ok(admin_conn) => {
                                    let msg = format!("Dropped database '{database}'");
                                    let _ = window_handle.update(cx, |_, window, cx| {
                                        push_toast(
                                            ToastKind::Success,
                                            "Database Dropped".into(),
                                            msg.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                    let _ = this.update(cx, |ws, cx| {
                                        ws.active_connections.insert(conn_id, admin_conn.clone());
                                        ws.schema_browser.update(cx, |sb, cx| {
                                            sb.set_connection(Some(conn_id), Some(admin_conn), cx);
                                            sb.refresh(cx);
                                        });
                                        ws.set_status(msg, cx);
                                    });
                                }
                                Err(msg) => {
                                    let _ = window_handle.update(cx, |_, window, cx| {
                                        push_toast(
                                            ToastKind::Error,
                                            "Drop Database Failed".into(),
                                            msg.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                    let _ = this.update(cx, |ws, cx| {
                                        ws.set_error(format!("Drop database failed: {msg}"), cx);
                                    });
                                }
                            }
                        })
                        .detach();
                    });
                }
            }),
            window,
            cx,
        );
    }

    fn confirm_and_run_destructive_ddl(
        &mut self,
        conn: Arc<dyn DbConnection>,
        kind: DestructiveDdlKind,
        refresh_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.entity().downgrade();
        let conn_for_exec = conn.clone();
        open_ddl_confirm_dialog(
            Some(conn),
            kind,
            Rc::new(move |sql, window, cx| {
                let window_handle = window.window_handle();
                if let Some(ws) = entity.upgrade() {
                    let conn = conn_for_exec.clone();
                    ws.update(cx, |ws, cx| {
                        ws.set_status(format!("Executing: {sql}"), cx);
                        cx.spawn(async move |this, cx| {
                            let sql_exec = sql.clone();
                            let res = runtime::run_on_tokio(async move {
                                conn.execute_batch(&sql_exec)
                                    .await
                                    .map_err(|e| e.to_string())
                            })
                            .await;

                            let _ = window_handle.update(cx, |_, window, cx| {
                                let _ = this.update(cx, |ws, cx| match res {
                                    Ok(()) => {
                                        push_toast(
                                            ToastKind::Success,
                                            "Completed".into(),
                                            sql.clone(),
                                            window,
                                            cx,
                                        );
                                        ws.set_status(format!("Completed: {sql}"), cx);
                                        if refresh_after {
                                            ws.schema_browser.update(cx, |sb, cx| sb.refresh(cx));
                                        }
                                    }
                                    Err(err) => {
                                        push_toast(
                                            ToastKind::Error,
                                            "SQL Failed".into(),
                                            err.clone(),
                                            window,
                                            cx,
                                        );
                                        ws.set_error(format!("SQL failed: {err}"), cx);
                                    }
                                });
                            });
                        })
                        .detach();
                    });
                }
            }),
            window,
            cx,
        );
    }

    fn export_tab_results(
        &mut self,
        tab_entity: Entity<QueryTab>,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ext = match format {
            ExportFormat::Csv => "csv",
            ExportFormat::Json => "json",
        };
        let default_name = format!("queryn_export_{}.{ext}", Utc::now().format("%Y%m%d_%H%M%S"));
        let default_dir = platform::default_user_dir();

        let (conn, last_sql, cols, rows) = {
            let tab = tab_entity.read(cx);
            let delegate = tab.table_state.read(cx).delegate();
            (
                tab.connection.clone(),
                tab.last_executed_sql.clone(),
                delegate.columns().to_vec(),
                delegate.rows().to_vec(),
            )
        };

        let path_rx = cx.prompt_for_new_path(&default_dir, Some(&default_name));
        let window_handle = window.window_handle();
        self.set_status("Select export destination…", cx);

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path_rx.await else {
                return;
            };

            let _ = this.update(cx, |ws, cx| {
                ws.set_status(format!("Exporting to {}…", path.display()), cx);
            });

            let path_for_task = path.clone();
            let result = if let (Some(pg), Some(sql)) = (conn, last_sql) {
                runtime::run_on_tokio(async move {
                    match format {
                        ExportFormat::Csv => pg.export_query_to_csv(&sql, &path_for_task).await,
                        ExportFormat::Json => pg.export_query_to_json(&sql, &path_for_task).await,
                    }
                })
                .await
            } else {
                runtime::run_blocking(move || match format {
                    ExportFormat::Csv => export_rows_to_csv(&cols, &rows, &path_for_task),
                    ExportFormat::Json => export_rows_to_json(&cols, &rows, &path_for_task),
                })
                .await
            };

            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |ws, cx| match result {
                    Ok(count) => {
                        let msg = format!("Exported {count} row(s) to {}", path.display());
                        push_toast(
                            ToastKind::Success,
                            "Export Complete".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                        ws.set_status(msg, cx);
                    }
                    Err(err) => {
                        push_toast(
                            ToastKind::Error,
                            "Export Failed".into(),
                            err.to_string(),
                            window,
                            cx,
                        );
                        ws.set_error(format!("Export failed: {err}"), cx);
                    }
                });
            });
        })
        .detach();
    }

    fn record_history(&mut self, entry: QueryHistoryEntry, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || {
                storage.record_history(&entry)?;
                storage.list_history(200)
            })
            .await;

            if let Ok(entries) = res {
                let _ = this.update(cx, |ws, cx| {
                    ws.history_panel
                        .update(cx, |panel, cx| panel.set_entries(entries, cx));
                });
            }
        })
        .detach();
    }

    fn reload_history(&mut self, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || storage.list_history(200)).await;
            if let Ok(entries) = res {
                let _ = this.update(cx, |ws, cx| {
                    ws.history_panel
                        .update(cx, |panel, cx| panel.set_entries(entries, cx));
                });
            }
        })
        .detach();
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || storage.clear_history()).await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(()) => {
                    ws.history_panel
                        .update(cx, |panel, cx| panel.set_entries(Vec::new(), cx));
                    ws.set_status("Query history cleared", cx);
                }
                Err(err) => {
                    ws.set_error(format!("Failed to clear history: {err}"), cx);
                }
            });
        })
        .detach();
    }

    fn reload_saved_queries(&mut self, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || storage.list_saved_queries()).await;
            if let Ok(queries) = res {
                let _ = this.update(cx, |ws, cx| {
                    ws.saved_queries_panel
                        .update(cx, |panel, cx| panel.set_queries(queries, cx));
                });
            }
        })
        .detach();
    }

    fn save_query(&mut self, saved: SavedQuery, window: &mut Window, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        let name = saved.name.clone();
        let folder = saved.folder.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || {
                storage.save_query(&saved)?;
                storage.list_saved_queries()
            })
            .await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |ws, cx| match res {
                    Ok(queries) => {
                        ws.saved_queries_panel
                            .update(cx, |panel, cx| panel.set_queries(queries, cx));
                        ws.show_saved_queries = true;
                        let msg = format!("Saved '{name}' in '{folder}'");
                        push_toast(
                            ToastKind::Success,
                            "Query Saved".into(),
                            msg.clone(),
                            window,
                            cx,
                        );
                        ws.set_status(msg, cx);
                    }
                    Err(err) => {
                        push_toast(
                            ToastKind::Error,
                            "Save Failed".into(),
                            err.to_string(),
                            window,
                            cx,
                        );
                        ws.set_error(format!("Failed to save query: {err}"), cx);
                    }
                });
            });
        })
        .detach();
    }

    fn delete_saved_query(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || {
                storage.delete_saved_query(id)?;
                storage.list_saved_queries()
            })
            .await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(queries) => {
                    ws.saved_queries_panel
                        .update(cx, |panel, cx| panel.set_queries(queries, cx));
                    ws.set_status("Deleted saved query", cx);
                }
                Err(err) => {
                    ws.set_error(format!("Failed to delete saved query: {err}"), cx);
                }
            });
        })
        .detach();
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(index);
        let tab_id = removed.read(cx).id;
        self.tab_subscriptions.remove(&tab_id);
        if self
            .renaming_tab
            .as_ref()
            .is_some_and(|(rid, _)| *rid == tab_id)
        {
            self.renaming_tab = None;
            self._rename_sub = None;
        }

        if self.tabs.is_empty() {
            self.add_query_tab(None, None, window, cx);
        } else if self.active_tab_index >= self.tabs.len() {
            self.active_tab_index = self.tabs.len() - 1;
        }
        cx.notify();
    }

    fn close_other_tabs(&mut self, keep_index: usize, cx: &mut Context<Self>) {
        if keep_index >= self.tabs.len() {
            return;
        }
        let kept = self.tabs[keep_index].clone();
        let kept_id = kept.read(cx).id;
        self.tabs.retain(|t| t.read(cx).id == kept_id);
        self.tab_subscriptions.retain(|id, _| *id == kept_id);
        self.active_tab_index = 0;
        if self
            .renaming_tab
            .as_ref()
            .is_some_and(|(rid, _)| *rid != kept_id)
        {
            self.renaming_tab = None;
            self._rename_sub = None;
        }
        cx.notify();
    }

    fn start_renaming_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index).cloned() else {
            return;
        };
        let (tab_id, current_title) = {
            let t = tab.read(cx);
            (t.id, t.title.clone())
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(current_title)
                .placeholder("Tab name")
        });
        input.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => {
                this.commit_tab_rename(cx);
            }
            _ => {}
        });
        self.active_tab_index = index;
        self.renaming_tab = Some((tab_id, input));
        self._rename_sub = Some(sub);
        cx.notify();
    }

    fn commit_tab_rename(&mut self, cx: &mut Context<Self>) {
        let Some((tab_id, input)) = self.renaming_tab.take() else {
            return;
        };
        self._rename_sub = None;
        let new_title = input.read(cx).value().trim().to_string();
        if !new_title.is_empty()
            && let Some(tab) = self.tabs.iter().find(|t| t.read(cx).id == tab_id).cloned()
        {
            tab.update(cx, |t, cx| {
                t.title = new_title;
                cx.notify();
            });
        }
        cx.notify();
    }

    fn run_active_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active_tab_index).cloned() {
            tab.update(cx, |t, cx| t.run_smart(cx));
        }
    }

    fn bind_active_tab_connection(&mut self, cx: &mut Context<Self>) {
        let (conn_id, conn_name, db_name, conn) = self.active_connection_info();
        if let Some(tab) = self.tabs.get(self.active_tab_index).cloned() {
            tab.update(cx, |t, cx| {
                t.set_connection(conn_id, conn_name, db_name, conn, cx);
            });
        }
    }

    fn reload_connections(&mut self, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime::run_blocking(move || storage.list_connections()).await;
            let _ = this.update(cx, |ws, cx| match result {
                Ok(list) => {
                    ws.connections = list;
                    #[cfg(debug_assertions)]
                    if let Some(id) = ws.pending_reconnect.take()
                        && let Some(cfg) = ws.connections.iter().find(|c| c.id == id).cloned()
                    {
                        ws.connect_to(cfg, cx);
                    }
                    cx.notify();
                }
                Err(err) => {
                    ws.set_error(format!("Failed to load connections: {err}"), cx);
                }
            });
        })
        .detach();
    }

    fn set_status(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.status_message = msg.into();
        self.status_is_error = false;
        cx.notify();
    }

    fn set_error(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.status_message = msg.into();
        self.status_is_error = true;
        cx.notify();
    }

    fn open_new_connection_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().downgrade();
        let on_save = Rc::new(
            move |cfg: ConnectionConfig,
                  password: Option<SecretPassword>,
                  _window: &mut Window,
                  cx: &mut App| {
                if let Some(ws) = entity.upgrade() {
                    ws.update(cx, |ws, cx| ws.save_connection(cfg, password, cx));
                }
            },
        );
        open_connection_dialog(None, None, on_save, window, cx);
    }

    fn open_edit_connection_modal(
        &mut self,
        cfg: ConnectionConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conn_id = cfg.id;
        let entity = cx.entity().downgrade();
        let window_handle = window.window_handle();

        let uses_pw = cfg.driver.uses_password();
        cx.spawn(async move |_this, cx| {
            let existing_pw = if uses_pw {
                runtime::run_blocking(move || Keychain::get_password(conn_id))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            let _ = window_handle.update(cx, |_, window, cx| {
                let entity_for_save = entity.clone();
                let on_save = Rc::new(
                    move |updated: ConnectionConfig,
                          password: Option<SecretPassword>,
                          _window: &mut Window,
                          cx: &mut App| {
                        if let Some(ws) = entity_for_save.upgrade() {
                            ws.update(cx, |ws, cx| ws.save_connection(updated, password, cx));
                        }
                    },
                );
                open_connection_dialog(Some(cfg), existing_pw, on_save, window, cx);
            });
        })
        .detach();
    }

    fn save_connection(
        &mut self,
        cfg: ConnectionConfig,
        password: Option<SecretPassword>,
        cx: &mut Context<Self>,
    ) {
        let storage = self.storage.clone();
        let name = cfg.name.clone();
        let id = cfg.id;

        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || {
                storage.save_connection(&cfg)?;
                if cfg.driver.uses_password()
                    && let Some(pw) = password
                {
                    Keychain::set_password(id, &pw)?;
                }
                storage.list_connections()
            })
            .await;

            let _ = this.update(cx, |ws, cx| match res {
                Ok(list) => {
                    ws.connections = list;
                    ws.set_status(format!("Saved connection '{name}'"), cx);
                }
                Err(err) => {
                    ws.set_error(format!("Failed to save connection: {err}"), cx);
                }
            });
        })
        .detach();
    }

    fn unbind_connection_from_all_tabs(&mut self, id: Uuid, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if tab.read(cx).connection_id == Some(id) {
                tab.update(cx, |t, cx| t.set_connection(None, None, None, None, cx));
            }
        }
    }

    fn delete_connection(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let storage = self.storage.clone();
        self.connecting_ids.remove(&id);
        self.active_connections.remove(&id);
        self.active_databases.remove(&id);
        self.schema_browser
            .update(cx, |sb, cx| sb.clear_server(id, cx));
        self.unbind_connection_from_all_tabs(id, cx);
        if self.selected_connection_id == Some(id) {
            self.selected_connection_id = None;
        }
        self.connections.retain(|c| c.id != id);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = runtime::run_blocking(move || {
                storage.delete_connection(id)?;
                let _ = Keychain::delete_password(id);
                storage.list_connections()
            })
            .await;

            let _ = this.update(cx, |ws, cx| match res {
                Ok(list) => {
                    ws.connections = list;
                    ws.set_status("Connection deleted", cx);
                }
                Err(err) => {
                    ws.set_error(format!("Failed to delete connection: {err}"), cx);
                }
            });
        })
        .detach();
    }

    fn connect_to(&mut self, cfg: ConnectionConfig, cx: &mut Context<Self>) {
        let id = cfg.id;
        self.selected_connection_id = Some(id);

        if let Some(pg) = self.active_connections.get(&id).cloned() {
            self.schema_browser
                .update(cx, |sb, cx| sb.set_connection(Some(id), Some(pg), cx));
            self.bind_active_tab_connection(cx);
            self.set_status(format!("Active: {}", cfg.name), cx);
            return;
        }

        if self.connecting_ids.contains_key(&id) {
            return;
        }

        self.connecting_ids.insert(id, true);
        let name = cfg.name.clone();
        self.set_status(format!("Connecting to '{name}'…"), cx);

        let uses_pw = cfg.driver.uses_password();
        let storage = self.storage.clone();
        cx.spawn(async move |this, cx| {
            let password = if uses_pw {
                let pw_res = runtime::run_blocking(move || Keychain::get_password(id)).await;
                match pw_res {
                    Ok(pw) => pw,
                    Err(err) => {
                        let _ = this.update(cx, |ws, cx| {
                            ws.connecting_ids.remove(&id);
                            ws.set_error(format!("Keychain error: {err}"), cx);
                        });
                        return;
                    }
                }
            } else {
                None
            };

            let last_db = if cfg.driver != queryn_core::DriverKind::Sqlite {
                runtime::run_blocking(move || storage.get_last_database(id))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            let conn_res = runtime::run_on_tokio(async move {
                if let Some(saved_db) = last_db
                    && !saved_db.is_empty()
                    && saved_db != cfg.database
                {
                    let mut restored_cfg = cfg.clone();
                    restored_cfg.database = saved_db;
                    if let Ok(conn) = drivers::connect(&restored_cfg, password.as_ref()).await {
                        return Ok(conn);
                    }
                }
                drivers::connect(&cfg, password.as_ref()).await
            })
            .await;

            let _ = this.update(cx, |ws, cx| {
                // If user disconnected or deleted this connection while connecting, drop it.
                if ws.connecting_ids.remove(&id).is_none()
                    || !ws.connections.iter().any(|c| c.id == id)
                {
                    return;
                }
                match conn_res {
                    Ok(conn) => {
                        // Warn when another active connection targets the same endpoint
                        // (e.g. `localhost:5432` and `127.0.0.1:5432` are the same server).
                        let is_loopback = |h: &str| {
                            matches!(h.trim().to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]")
                        };
                        let same_endpoint = |a: &ConnectionConfig, b: &ConnectionConfig| {
                            a.driver == b.driver
                                && a.port == b.port
                                && a.driver != queryn_core::DriverKind::Sqlite
                                && (a.host.eq_ignore_ascii_case(&b.host)
                                    || (is_loopback(&a.host) && is_loopback(&b.host)))
                        };
                        let duplicate_of = ws
                            .connections
                            .iter()
                            .find(|c| c.id == id)
                            .and_then(|this_cfg| {
                                ws.connections.iter().find(|other| {
                                    other.id != id
                                        && ws.active_connections.contains_key(&other.id)
                                        && same_endpoint(this_cfg, other)
                                })
                            })
                            .map(|c| c.name.clone());

                        let initial_db = conn.database_name().to_string();
                        ws.active_connections.insert(id, conn.clone());
                        if !initial_db.is_empty() {
                            ws.active_databases
                                .insert(id, (initial_db, conn.clone()));
                        }
                        ws.schema_browser
                            .update(cx, |sb, cx| sb.set_connection(Some(id), Some(conn), cx));
                        ws.bind_active_tab_connection(cx);
                        if let Some(other_name) = duplicate_of {
                            ws.set_status(
                                format!(
                                    "Connected to '{name}' — note: same server endpoint as active connection '{other_name}'"
                                ),
                                cx,
                            );
                        } else {
                            ws.set_status(format!("Connected to '{name}'"), cx);
                        }
                    }
                    Err(err) => {
                        ws.set_error(format!("Connection failed: {err}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn disconnect(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let was_connecting = self.connecting_ids.remove(&id).is_some();
        let was_connected = self.active_connections.remove(&id).is_some();
        self.active_databases.remove(&id);
        self.schema_browser
            .update(cx, |sb, cx| sb.clear_server(id, cx));
        self.unbind_connection_from_all_tabs(id, cx);
        if self.selected_connection_id == Some(id) {
            self.selected_connection_id = None;
        }
        if was_connected || was_connecting {
            self.set_status("Disconnected", cx);
        } else {
            cx.notify();
        }
    }

    fn render_sidebar(&self, cx: &Context<Self>) -> impl IntoElement {
        v_resizable("sidebar-vertical-split")
            .child(
                resizable_panel()
                    .size(px(220.))
                    .size_range(px(120.)..px(500.))
                    .child(self.render_connections_panel(cx)),
            )
            .child(
                resizable_panel()
                    .size_range(px(160.)..px(1200.))
                    .child(self.schema_browser.clone()),
            )
    }

    fn render_connections_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .v_flex()
            .size_full()
            .bg(theme.sidebar)
            .text_color(theme.sidebar_foreground)
            .child(
                div()
                    .h_flex()
                    .h(px(38.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(IconName::Server)
                                    .size_4()
                                    .text_color(theme.primary),
                            )
                            .child(Label::new("Connections").text_sm().font_semibold()),
                    )
                    .child(
                        Button::new("new-connection")
                            .primary()
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("New")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_new_connection_modal(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .p_2()
                    .gap_1()
                    .when(self.connections.is_empty(), |el| {
                        el.p_3().gap_2().child(
                            Label::new(
                                "No connections yet. Click '+ New' to add a database connection.",
                            )
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        )
                    })
                    .children(self.connections.iter().map(|cfg| {
                        let id = cfg.id;
                        let is_connected = self.active_connections.contains_key(&id);
                        let is_connecting = self.connecting_ids.contains_key(&id);
                        let is_selected = self.selected_connection_id == Some(id);
                        let cfg_connect = cfg.clone();
                        let cfg_edit = cfg.clone();

                        let dot_color = if is_connected {
                            theme.success
                        } else if is_connecting {
                            theme.warning
                        } else {
                            theme.muted_foreground.opacity(0.4)
                        };

                        div()
                            .id(SharedString::from(format!("conn-row-{id}")))
                            .h_flex()
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .rounded(px(6.))
                            .when(is_selected, |el| el.bg(theme.list_active))
                            .hover(|el| el.bg(theme.list_hover))
                            .child(
                                div()
                                    .id(SharedString::from(format!("conn-select-{id}")))
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.connect_to(cfg_connect.clone(), cx);
                                    }))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                Icon::new(IconName::Database)
                                                    .size_3p5()
                                                    .text_color(dot_color)
                                                    .flex_none(),
                                            )
                                            .child(
                                                Label::new(cfg.name.clone())
                                                    .text_sm()
                                                    .font_medium(),
                                            )
                                            .when_some(
                                                cfg.environment
                                                    .badge_text()
                                                    .zip(env_badge_color(cfg.environment, theme)),
                                                |el, (badge, color)| {
                                                    el.child(
                                                        div()
                                                            .px_1()
                                                            .rounded(px(3.))
                                                            .bg(color.opacity(0.18))
                                                            .text_size(px(9.5))
                                                            .font_semibold()
                                                            .text_color(color)
                                                            .flex_none()
                                                            .child(badge),
                                                    )
                                                },
                                            )
                                            .when(cfg.read_only, |el| {
                                                el.child(
                                                    div()
                                                        .px_1()
                                                        .rounded(px(3.))
                                                        .bg(theme.muted_foreground.opacity(0.18))
                                                        .text_size(px(9.5))
                                                        .font_semibold()
                                                        .text_color(theme.muted_foreground)
                                                        .flex_none()
                                                        .child("RO"),
                                                )
                                            }),
                                    )
                                    .child(
                                        Label::new(cfg.display_address())
                                            .text_xs()
                                            .text_color(theme.muted_foreground),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .gap_0p5()
                                    .flex_none()
                                    .when(is_connected || is_connecting, |el| {
                                        el.child(
                                            Button::new(format!("disc-{id}"))
                                                .ghost()
                                                .xsmall()
                                                .icon(IconName::Unplug)
                                                .tooltip("Disconnect")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.disconnect(id, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new(format!("edit-{id}"))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::Pencil)
                                            .tooltip("Edit connection")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.open_edit_connection_modal(
                                                    cfg_edit.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(format!("del-{id}"))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::Trash)
                                            .tooltip("Delete connection")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.delete_connection(id, cx);
                                            })),
                                    ),
                            )
                    })),
            )
    }

    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let active_id = self.tabs.get(self.active_tab_index).map(|t| t.read(cx).id);
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if let Some(id) = active_id
            && let Some(new_idx) = self.tabs.iter().position(|t| t.read(cx).id == id)
        {
            self.active_tab_index = new_idx;
        }
        cx.notify();
    }

    fn render_main_area(&self, cx: &Context<Self>) -> impl IntoElement {
        if self.show_settings {
            return self.settings_page.clone().into_any_element();
        }
        if self.show_erd {
            return self.erd_view.clone().into_any_element();
        }

        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let active_tab = self.tabs.get(self.active_tab_index).cloned();

        let ws_weak = cx.entity().downgrade();
        let tab_bar = div()
            .h_flex()
            .w_full()
            .h(px(38.))
            .items_center()
            .bg(theme.tab_bar)
            .child(
                div()
                    .id("query-tabs-scroll")
                    .h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px_1p5()
                    .gap_1()
                    .items_center()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_bar_scroll)
                    .children(self.tabs.iter().enumerate().map(|(ix, tab_entity)| {
                        let tab_ref = tab_entity.read(cx);
                        let tab_id = tab_ref.id;
                        let title = tab_ref.title.clone();
                        let is_running = tab_ref.is_running;
                        let is_table = tab_ref.table_viewer.is_some();
                        let is_active = ix == self.active_tab_index;
                        let is_renaming = self
                            .renaming_tab
                            .as_ref()
                            .is_some_and(|(rid, _)| *rid == tab_id);
                        let rename_input = if is_renaming {
                            self.renaming_tab.as_ref().map(|(_, inp)| inp.clone())
                        } else {
                            None
                        };
                        let label = if is_running {
                            format!("● {title}")
                        } else {
                            title.clone()
                        };
                        let tab_icon = if is_table {
                            IconName::Table2
                        } else {
                            IconName::FileCode
                        };
                        let tab_env = tab_ref
                            .connection
                            .as_ref()
                            .map(|c| (c.config().environment, c.config().read_only));
                        let tab_env_dot = tab_env.and_then(|(e, _)| env_badge_color(e, theme));
                        let tab_ro = tab_env.is_some_and(|(_, ro)| ro);
                        let drag_payload = DraggedTab {
                            index: ix,
                            title,
                            is_table,
                        };
                        let ws_menu = ws_weak.clone();
                        let tabs_len = self.tabs.len();

                        div()
                            .id(SharedString::from(format!("query-tab-{tab_id}")))
                            .h_flex()
                            .h(px(28.))
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .rounded(px(6.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .border_1()
                            .when(is_active, |el| {
                                el.bg(theme.background)
                                    .border_color(theme.border)
                                    .text_color(theme.foreground)
                                    .shadow_xs()
                            })
                            .when(!is_active, |el| {
                                el.bg(gpui_kit::transparent_black())
                                    .border_color(gpui_kit::transparent_black())
                                    .text_color(theme.muted_foreground)
                                    .hover(|s| s.bg(theme.list_hover).text_color(theme.foreground))
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    if ev.click_count >= 2 {
                                        this.start_renaming_tab(ix, window, cx);
                                    } else {
                                        this.active_tab_index = ix;
                                        cx.notify();
                                    }
                                }),
                            )
                            .on_drag(drag_payload, |drag, _offset, _window, cx| {
                                cx.new(|_| DraggedTabView {
                                    title: drag.title.clone(),
                                    is_table: drag.is_table,
                                })
                            })
                            .drag_over::<DraggedTab>(|style, _, _, cx| {
                                style
                                    .border_l_2()
                                    .border_color(cx.theme().primary)
                                    .bg(cx.theme().primary.opacity(0.12))
                            })
                            .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                                this.move_tab(dragged.index, ix, cx);
                            }))
                            .when_some(tab_env_dot, |el, color| {
                                el.child(div().size(px(6.)).rounded_full().bg(color).flex_none())
                            })
                            .child(Icon::new(tab_icon).size_3p5().flex_none().text_color(
                                if is_running {
                                    theme.warning
                                } else if is_table {
                                    theme.primary
                                } else if is_active {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .when(tab_ro, |el| {
                                el.child(
                                    Icon::new(IconName::Lock)
                                        .size_3()
                                        .flex_none()
                                        .text_color(theme.muted_foreground),
                                )
                            })
                            .child(if let Some(inp) = rename_input {
                                div()
                                    .w(px(130.))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(Input::new(&inp).xsmall())
                                    .into_any_element()
                            } else {
                                div()
                                    .text_xs()
                                    .when(is_active, |el| el.font_medium())
                                    .whitespace_nowrap()
                                    .child(label)
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("close-tab-{tab_id}")))
                                    .h_flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(18.))
                                    .ml_1()
                                    .rounded(px(4.))
                                    .text_color(theme.muted_foreground)
                                    .hover(|s| s.bg(theme.secondary).text_color(theme.foreground))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.close_tab(ix, window, cx);
                                    }))
                                    .child(Icon::new(IconName::X).size_3()),
                            )
                            .context_menu(move |menu, _, _| {
                                let ws_rename = ws_menu.clone();
                                let ws_close = ws_menu.clone();
                                let ws_close_others = ws_menu.clone();
                                menu.item(PopupMenuItem::new("Rename Tab").on_click(
                                    move |_, window, cx| {
                                        if let Some(ws) = ws_rename.upgrade() {
                                            ws.update(cx, |this, cx| {
                                                this.start_renaming_tab(ix, window, cx);
                                            });
                                        }
                                    },
                                ))
                                .separator()
                                .item(PopupMenuItem::new("Close Tab").on_click(
                                    move |_, window, cx| {
                                        if let Some(ws) = ws_close.upgrade() {
                                            ws.update(cx, |this, cx| {
                                                this.close_tab(ix, window, cx);
                                            });
                                        }
                                    },
                                ))
                                .when(tabs_len > 1, |m| {
                                    m.item(PopupMenuItem::new("Close Other Tabs").on_click(
                                        move |_, _, cx| {
                                            if let Some(ws) = ws_close_others.upgrade() {
                                                ws.update(cx, |this, cx| {
                                                    this.close_other_tabs(ix, cx);
                                                });
                                            }
                                        },
                                    ))
                                })
                            })
                    }))
                    .child(
                        div()
                            .id("tab-bar-drop-end")
                            .flex_1()
                            .h_full()
                            .min_w(px(24.))
                            .drag_over::<DraggedTab>(|style, _, _, cx| {
                                style.bg(cx.theme().primary.opacity(0.1))
                            })
                            .on_drop(cx.listener(|this, dragged: &DraggedTab, _, cx| {
                                let last = this.tabs.len().saturating_sub(1);
                                this.move_tab(dragged.index, last, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .h_full()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .border_l_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("quick-search-trigger")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Search)
                            .label("Quick Search")
                            .tooltip("Jump to any table or view (Ctrl+K / Ctrl+P)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_quick_search(window, cx);
                            })),
                    )
                    .child(
                        Button::new("add-tab")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip("New Query Tab (Ctrl+T)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_query_tab(None, None, window, cx);
                            })),
                    )
                    .child(
                        Button::new("toggle-saved")
                            .xsmall()
                            .icon(IconName::Bookmark)
                            .label("Saved")
                            .when(self.show_saved_queries, |b| b.primary())
                            .when(!self.show_saved_queries, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_saved_queries = !this.show_saved_queries;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("toggle-history")
                            .xsmall()
                            .icon(IconName::Clock)
                            .label("History")
                            .when(self.show_history, |b| b.primary())
                            .when(!self.show_history, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_history = !this.show_history;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("toggle-theme")
                            .ghost()
                            .xsmall()
                            .icon(if is_dark {
                                IconName::Sun
                            } else {
                                IconName::Moon
                            })
                            .label(if is_dark { "Light" } else { "Dark" })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_light_dark(window, cx);
                            })),
                    )
                    .child(
                        Button::new("open-settings")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Settings)
                            .label("Settings")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_settings = true;
                                cx.notify();
                            })),
                    ),
            );

        div()
            .h_flex()
            .size_full()
            .bg(theme.background)
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        div()
                            .border_b_1()
                            .border_color(theme.border)
                            .bg(theme.tab_bar)
                            .child(tab_bar),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .when_some(active_tab, |el, tab| el.child(tab)),
                    ),
            )
            .when(self.show_saved_queries, |el| {
                el.child(
                    div()
                        .w(px(300.))
                        .h_full()
                        .child(self.saved_queries_panel.clone()),
                )
            })
            .when(self.show_history, |el| {
                el.child(div().w(px(300.)).h_full().child(self.history_panel.clone()))
            })
            .into_any_element()
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let status_color = if self.status_is_error {
            theme.danger
        } else {
            theme.muted_foreground
        };
        let connected_count = self.active_connections.len();
        let active_cfg = self
            .selected_connection_id
            .and_then(|id| self.connections.iter().find(|c| c.id == id));
        let active_env_badge = active_cfg.and_then(|c| {
            c.environment
                .badge_text()
                .zip(env_badge_color(c.environment, theme))
        });
        let active_read_only = active_cfg.is_some_and(|c| c.read_only);
        let active_driver_label = active_cfg.map(|c| c.driver.display_name()).unwrap_or("SQL");
        let single_line_status = self
            .status_message
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");

        div()
            .h_flex()
            .flex_shrink_0()
            .h(px(28.))
            .px_3()
            .gap_4()
            .items_center()
            .justify_between()
            .overflow_hidden()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .text_xs()
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        Icon::new(if self.status_is_error {
                            IconName::CircleX
                        } else {
                            IconName::CircleCheck
                        })
                        .size_3p5()
                        .flex_none()
                        .text_color(if self.status_is_error {
                            theme.danger
                        } else {
                            theme.success
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .text_color(status_color)
                            .child(single_line_status),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_color(theme.muted_foreground)
                    .when_some(active_env_badge, |el, (badge, color)| {
                        el.child(
                            div()
                                .px_1p5()
                                .rounded(px(3.))
                                .bg(color.opacity(0.18))
                                .text_size(px(10.))
                                .font_semibold()
                                .text_color(color)
                                .child(badge),
                        )
                    })
                    .when(active_read_only, |el| {
                        el.child(
                            div()
                                .h_flex()
                                .gap_1()
                                .items_center()
                                .px_1p5()
                                .rounded(px(3.))
                                .bg(theme.warning.opacity(0.18))
                                .text_size(px(10.))
                                .font_semibold()
                                .text_color(theme.warning)
                                .child(Icon::new(IconName::Lock).size_3())
                                .child("READ-ONLY"),
                        )
                    })
                    .child(Icon::new(IconName::Database).size_3p5().text_color(
                        if connected_count > 0 {
                            theme.success
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(format!("{active_driver_label} · {connected_count} active")),
            )
    }
}

impl Render for QuerynWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

        div()
            .v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &RunQuery, _, cx| {
                this.run_active_tab(cx);
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                this.show_settings = false;
                this.add_query_tab(None, None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if !this.show_settings && !this.show_erd && !this.tabs.is_empty() {
                    let ix = this.active_tab_index;
                    this.close_tab(ix, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelQuery, window, cx| {
                if this.quick_search.is_some() {
                    this.close_quick_search(window, cx);
                    return;
                }
                if let Some(tab) = this.tabs.get(this.active_tab_index).cloned() {
                    tab.update(cx, |t, cx| t.cancel_query(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| {
                if let Some(tab) = this.tabs.get(this.active_tab_index).cloned() {
                    tab.update(cx, |t, cx| t.format_sql(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.show_settings = !this.show_settings;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &QuickSearch, window, cx| {
                this.open_quick_search(window, cx);
            }))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("main-horizontal-split")
                        .child(
                            resizable_panel()
                                .size(px(290.))
                                .size_range(px(220.)..px(520.))
                                .child(self.render_sidebar(cx)),
                        )
                        .child(resizable_panel().child(self.render_main_area(cx))),
                ),
            )
            .child(self.render_status_bar(cx))
            .when_some(self.quick_search.clone(), |el, modal| el.child(modal))
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Start the background multi-thread Tokio runtime before opening the UI.
    runtime::init_tokio_runtime();

    let storage = match LocalStorage::open_default() {
        Ok(s) => Arc::new(s),
        Err(err) => {
            tracing::error!("Failed to open local storage: {err}; falling back to in-memory");
            Arc::new(LocalStorage::open_in_memory().expect("in-memory sqlite must succeed"))
        }
    };

    let initial_settings = storage.load_settings().unwrap_or_default();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.bind_keys([
                KeyBinding::new("ctrl-q", Quit, None),
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("ctrl-enter", RunQuery, None),
                KeyBinding::new("cmd-enter", RunQuery, None),
                KeyBinding::new("ctrl-t", NewTab, None),
                KeyBinding::new("cmd-t", NewTab, None),
                KeyBinding::new("ctrl-w", CloseTab, None),
                KeyBinding::new("cmd-w", CloseTab, None),
                KeyBinding::new("escape", CancelQuery, None),
                KeyBinding::new("ctrl-shift-f", FormatSql, None),
                KeyBinding::new("cmd-shift-f", FormatSql, None),
                KeyBinding::new("ctrl-,", OpenSettings, None),
                KeyBinding::new("cmd-,", OpenSettings, None),
                KeyBinding::new("ctrl-k", QuickSearch, None),
                KeyBinding::new("cmd-k", QuickSearch, None),
                KeyBinding::new("ctrl-p", QuickSearch, None),
                KeyBinding::new("cmd-p", QuickSearch, None),
            ]);

            let app_title = if cfg!(debug_assertions) {
                "Queryn (DEV)"
            } else {
                "Queryn"
            };
            let bounds = Bounds::centered(None, size(px(1600.), px(960.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1024.), px(640.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(app_title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            let storage_for_window = storage.clone();
            let settings_for_window = initial_settings.clone();
            if let Err(err) = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    QuerynWorkspace::new(storage_for_window, settings_for_window, window, cx)
                })
            }) {
                tracing::error!("Failed to open Queryn window: {err:#}");
            }
        });
}
