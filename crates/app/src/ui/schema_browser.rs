use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::tree::{TreeEvent, TreeItem, TreeState, tree};
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{DbConnection, ObjectKind, SchemaCache};
use uuid::Uuid;

use crate::runtime;
use crate::ui::ddl_confirm_dialog::DestructiveDdlKind;
use crate::ui::editor_tabs::ExportFormat;

/// Events emitted by [`SchemaBrowserView`] for the workspace.
#[derive(Clone)]
pub enum SchemaBrowserEvent {
    DatabaseSelected {
        connection_id: Uuid,
        database: String,
        connection: Arc<dyn DbConnection>,
    },
    OpenTable {
        connection_id: Uuid,
        database: String,
        connection: Arc<dyn DbConnection>,
        schema: String,
        table: String,
    },
    OpenSqlTab {
        connection_id: Uuid,
        database: String,
        connection: Arc<dyn DbConnection>,
        title: String,
        sql: String,
        auto_run: bool,
    },
    ExportTable {
        connection: Arc<dyn DbConnection>,
        schema: String,
        table: String,
        format: ExportFormat,
    },
    ConfirmDestructiveDdl {
        connection: Arc<dyn DbConnection>,
        kind: DestructiveDdlKind,
        refresh_after: bool,
    },
    ViewErd {
        connection: Arc<dyn DbConnection>,
        database: String,
        schema: String,
        focus_table: Option<String>,
    },
    ViewDdl {
        connection_id: Uuid,
        database: String,
        connection: Arc<dyn DbConnection>,
        kind: String,
        schema: String,
        name: String,
    },
    RunSimpleDdl {
        connection: Arc<dyn DbConnection>,
        title: String,
        sql: String,
        refresh_after: bool,
    },
    CreateTableRequested {
        connection_id: Uuid,
        database: String,
        connection: Arc<dyn DbConnection>,
        schema: String,
    },
    CreateDatabaseRequested {
        connection: Arc<dyn DbConnection>,
    },
    CreateSchemaRequested {
        connection: Arc<dyn DbConnection>,
        database: String,
    },
    RenameTableRequested {
        connection: Arc<dyn DbConnection>,
        schema: String,
        table: String,
    },
    DuplicateTableRequested {
        connection: Arc<dyn DbConnection>,
        schema: String,
        table: String,
    },
    AlterTableRequested {
        connection: Arc<dyn DbConnection>,
        schema: String,
        table: String,
    },
    CreateIndexRequested {
        connection: Arc<dyn DbConnection>,
        schema: String,
        table: String,
    },
    BackupDatabase {
        connection: Arc<dyn DbConnection>,
        database: String,
    },
    RestoreDatabase {
        connection: Arc<dyn DbConnection>,
        database: String,
    },
    ExportDatabase {
        connection: Arc<dyn DbConnection>,
        database: String,
        format: ExportFormat,
    },
    DropDatabaseRequested {
        connection_id: Uuid,
        connection: Arc<dyn DbConnection>,
        database: String,
        force: bool,
    },
    Error(String),
}

impl EventEmitter<SchemaBrowserEvent> for SchemaBrowserView {}

/// Virtualized, lazily-loaded PostgreSQL server & schema browser backed by `pg_catalog`.
///
/// Connects to the PostgreSQL server once, lists all databases, and lazily opens per-database
/// connections and introspects schemas/objects/columns on demand.
pub struct SchemaBrowserView {
    tree_state: Entity<TreeState>,
    search_input: Entity<InputState>,
    active_connection_id: Option<Uuid>,
    server_connection: Option<Arc<dyn DbConnection>>,
    /// Per-server list of databases.
    databases: HashMap<Uuid, Vec<String>>,
    /// Lazily established connections per `(server_id, database_name)`.
    db_connections: HashMap<(Uuid, String), Arc<dyn DbConnection>>,
    /// Currently selected database name per server (highlighted in the tree).
    selected_database: HashMap<Uuid, String>,
    /// Per-`(server_id, database_name)` schema cache.
    caches: HashMap<(Uuid, String), SchemaCache>,
    expanded_ids: HashSet<String>,
    loading_ids: HashSet<String>,
    _tree_sub: Subscription,
    _search_sub: Subscription,
}

impl SchemaBrowserView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let sub = cx.subscribe(&tree_state, Self::on_tree_event);
        let search_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Filter tables, views, functions…"));
        let search_sub = cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.rebuild_tree(cx);
            }
        });

        Self {
            tree_state,
            search_input,
            active_connection_id: None,
            server_connection: None,
            databases: HashMap::new(),
            db_connections: HashMap::new(),
            selected_database: HashMap::new(),
            caches: HashMap::new(),
            expanded_ids: HashSet::new(),
            loading_ids: HashSet::new(),
            _tree_sub: sub,
            _search_sub: search_sub,
        }
    }

    pub fn schema_cache(&self, conn_id: Uuid, database: &str) -> Option<&SchemaCache> {
        self.caches.get(&(conn_id, database.to_string()))
    }

    /// Store column metadata fetched on-demand (e.g. from SQL editor hover) into the cache.
    pub fn cache_columns(
        &mut self,
        conn_id: Uuid,
        database: &str,
        schema: String,
        table: String,
        columns: Vec<queryn_core::ColumnMeta>,
    ) {
        self.caches
            .entry((conn_id, database.to_string()))
            .or_default()
            .columns
            .insert((schema, table), columns);
    }

    /// Collect all cached tables, views, and materialized views across connected databases
    /// for Quick Search.
    pub fn cached_relations_for_quick_search(
        &self,
    ) -> Vec<(
        Uuid,
        String,
        Arc<dyn DbConnection>,
        queryn_core::DbObjectInfo,
    )> {
        let mut out = Vec::new();
        for ((conn_id, db_name), cache) in &self.caches {
            let Some(conn) = self.db_connections.get(&(*conn_id, db_name.clone())) else {
                continue;
            };
            for ((_, kind), objs) in &cache.objects {
                if !matches!(
                    kind,
                    ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
                ) {
                    continue;
                }
                for obj in objs {
                    out.push((*conn_id, db_name.clone(), conn.clone(), obj.clone()));
                }
            }
        }
        out
    }

    /// Store schema/object metadata fetched on-demand (e.g. by Quick Search) into the cache.
    pub fn cache_objects(
        &mut self,
        conn_id: Uuid,
        database: &str,
        conn: Arc<dyn DbConnection>,
        schema: String,
        kind: ObjectKind,
        objects: Vec<queryn_core::DbObjectInfo>,
    ) {
        self.db_connections
            .entry((conn_id, database.to_string()))
            .or_insert(conn);
        self.caches
            .entry((conn_id, database.to_string()))
            .or_default()
            .objects
            .insert((schema, kind), objects);
    }

    /// Bind the browser to an active PostgreSQL server connection and load all its databases.
    pub fn set_connection(
        &mut self,
        conn_id: Option<Uuid>,
        conn: Option<Arc<dyn DbConnection>>,
        cx: &mut Context<Self>,
    ) {
        self.active_connection_id = conn_id;
        self.server_connection = conn;

        if let (Some(id), Some(pg)) = (conn_id, self.server_connection.clone()) {
            let initial_db = pg.database_name().to_string();
            self.db_connections
                .entry((id, initial_db.clone()))
                .or_insert_with(|| pg.clone());
            self.selected_database
                .entry(id)
                .or_insert_with(|| initial_db.clone());

            if !self.databases.contains_key(&id) {
                self.load_databases(id, pg, cx);
            }
        }
        self.rebuild_tree(cx);
    }

    /// Clear caches for a disconnected/deleted server.
    pub fn clear_server(&mut self, conn_id: Uuid, cx: &mut Context<Self>) {
        self.databases.remove(&conn_id);
        self.selected_database.remove(&conn_id);
        self.db_connections.retain(|(id, _), _| *id != conn_id);
        self.caches.retain(|(id, _), _| *id != conn_id);
        if self.active_connection_id == Some(conn_id) {
            self.active_connection_id = None;
            self.server_connection = None;
        }
        self.rebuild_tree(cx);
    }

    /// Drop any cached per-database connection (e.g. before `DROP DATABASE`).
    pub fn drop_cached_db_connection(&mut self, conn_id: Uuid, database: &str) {
        self.db_connections.remove(&(conn_id, database.to_string()));
        self.caches.remove(&(conn_id, database.to_string()));
    }

    /// Clear cache and reload databases/schemas for the active server.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let (Some(id), Some(pg)) = (self.active_connection_id, self.server_connection.clone()) {
            self.databases.remove(&id);
            self.caches.retain(|(cid, _), _| *cid != id);
            self.loading_ids.clear();
            self.load_databases(id, pg, cx);
            self.rebuild_tree(cx);
        }
    }

    /// Switch the active database on the current server, connecting lazily if needed.
    fn use_database(&mut self, conn_id: Uuid, db_name: String, cx: &mut Context<Self>) {
        self.selected_database.insert(conn_id, db_name.clone());
        if let Some(pg) = self
            .db_connections
            .get(&(conn_id, db_name.clone()))
            .cloned()
        {
            cx.emit(SchemaBrowserEvent::DatabaseSelected {
                connection_id: conn_id,
                database: db_name,
                connection: pg,
            });
            self.rebuild_tree(cx);
            return;
        }

        let Some(server_pg) = self.server_connection.clone() else {
            return;
        };
        let load_key = format!("connect-db|{conn_id}|{db_name}");
        if !self.loading_ids.insert(load_key.clone()) {
            return;
        }
        self.rebuild_tree(cx);

        cx.spawn(async move |this, cx| {
            let db_for_connect = db_name.clone();
            let res =
                runtime::run_on_tokio(
                    async move { server_pg.connect_database(&db_for_connect).await },
                )
                .await;

            let _ = this.update(cx, |view, cx| {
                view.loading_ids.remove(&load_key);
                match res {
                    Ok(db_conn) => {
                        view.db_connections
                            .insert((conn_id, db_name.clone()), db_conn.clone());
                        cx.emit(SchemaBrowserEvent::DatabaseSelected {
                            connection_id: conn_id,
                            database: db_name,
                            connection: db_conn,
                        });
                        view.rebuild_tree(cx);
                    }
                    Err(err) => {
                        cx.emit(SchemaBrowserEvent::Error(format!(
                            "Failed to connect to database '{db_name}': {err}"
                        )));
                        view.rebuild_tree(cx);
                    }
                }
            });
        })
        .detach();
    }

    fn on_tree_event(
        &mut self,
        _tree: Entity<TreeState>,
        event: &TreeEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TreeEvent::Expanded(id) => {
                let id_str = id.to_string();
                self.expanded_ids.insert(id_str.clone());
                self.maybe_lazy_load(&id_str, cx);
            }
            TreeEvent::Collapsed(id) => {
                self.expanded_ids.remove(id.as_ref());
            }
        }
    }

    fn maybe_lazy_load(&mut self, node_id: &str, cx: &mut Context<Self>) {
        let Some(conn_id) = self.active_connection_id else {
            return;
        };
        let Some(server_pg) = self.server_connection.clone() else {
            return;
        };

        let parts: Vec<&str> = node_id.split('|').collect();
        match parts.as_slice() {
            ["db", _, db_name] => {
                let db_key = (conn_id, (*db_name).to_string());
                let loaded = self
                    .caches
                    .get(&db_key)
                    .and_then(|c| c.schemas.as_ref())
                    .is_some();
                if !loaded && self.loading_ids.insert(node_id.to_string()) {
                    let existing_db_conn = self.db_connections.get(&db_key).cloned();
                    let db_owned = (*db_name).to_string();
                    let node_owned = node_id.to_string();
                    self.rebuild_tree(cx);

                    cx.spawn(async move |this, cx| {
                        let res = runtime::run_on_tokio(async move {
                            let db_pg = match existing_db_conn {
                                Some(c) => c,
                                None => server_pg.connect_database(&db_owned).await?,
                            };
                            let schemas = db_pg.list_schemas().await?;
                            Ok::<_, queryn_core::QuerynError>((db_pg, schemas))
                        })
                        .await;

                        let _ = this.update(cx, |view, cx| {
                            view.loading_ids.remove(&node_owned);
                            match res {
                                Ok((db_pg, schemas)) => {
                                    view.db_connections.insert(db_key.clone(), db_pg.clone());
                                    view.caches.entry(db_key).or_default().schemas = Some(schemas);
                                    view.reload_expanded_nodes(conn_id, cx);
                                    view.rebuild_tree(cx);
                                }
                                Err(err) => {
                                    cx.emit(SchemaBrowserEvent::Error(format!(
                                        "Failed to load schemas: {err}"
                                    )));
                                    view.rebuild_tree(cx);
                                }
                            }
                        });
                    })
                    .detach();
                }
            }
            ["cat", _, db_name, schema, kind_key] => {
                let Some(kind) = parse_kind_key(kind_key) else {
                    return;
                };
                let db_key = (conn_id, (*db_name).to_string());
                let Some(pg) = self.db_connections.get(&db_key).cloned() else {
                    return;
                };
                let obj_key = ((*schema).to_string(), kind);
                let loaded = self
                    .caches
                    .get(&db_key)
                    .is_some_and(|c| c.objects.contains_key(&obj_key));
                if !loaded && self.loading_ids.insert(node_id.to_string()) {
                    let schema_owned = (*schema).to_string();
                    let node_owned = node_id.to_string();
                    self.rebuild_tree(cx);
                    cx.spawn(async move |this, cx| {
                        let res = runtime::run_on_tokio(async move {
                            pg.list_objects(&schema_owned, kind).await
                        })
                        .await;
                        let _ = this.update(cx, |view, cx| {
                            view.loading_ids.remove(&node_owned);
                            match res {
                                Ok(objs) => {
                                    view.caches
                                        .entry(db_key)
                                        .or_default()
                                        .objects
                                        .insert(obj_key, objs);
                                    view.rebuild_tree(cx);
                                }
                                Err(err) => {
                                    cx.emit(SchemaBrowserEvent::Error(format!(
                                        "Failed to load {kind}: {err}"
                                    )));
                                    view.rebuild_tree(cx);
                                }
                            }
                        });
                    })
                    .detach();
                }
            }
            ["obj", _, db_name, schema, kind_key, name] => {
                if *kind_key == ObjectKind::Function.key() {
                    return;
                }
                let db_key = (conn_id, (*db_name).to_string());
                let Some(pg) = self.db_connections.get(&db_key).cloned() else {
                    return;
                };
                let col_key = ((*schema).to_string(), (*name).to_string());
                let loaded = self
                    .caches
                    .get(&db_key)
                    .is_some_and(|c| c.columns.contains_key(&col_key));
                if !loaded && self.loading_ids.insert(node_id.to_string()) {
                    let schema_owned = (*schema).to_string();
                    let name_owned = (*name).to_string();
                    let node_owned = node_id.to_string();
                    let is_table = *kind_key == ObjectKind::Table.key();
                    self.rebuild_tree(cx);
                    cx.spawn(async move |this, cx| {
                        let res = runtime::run_on_tokio(async move {
                            let cols = pg.list_columns(&schema_owned, &name_owned).await?;
                            let idxs = if is_table {
                                pg.list_indexes(&schema_owned, &name_owned)
                                    .await
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            let cons = if is_table {
                                pg.list_constraints(&schema_owned, &name_owned)
                                    .await
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            Ok::<_, queryn_core::QuerynError>((cols, idxs, cons))
                        })
                        .await;

                        let _ = this.update(cx, |view, cx| {
                            view.loading_ids.remove(&node_owned);
                            match res {
                                Ok((cols, idxs, cons)) => {
                                    let cache = view.caches.entry(db_key).or_default();
                                    cache.columns.insert(col_key.clone(), cols);
                                    if !idxs.is_empty() {
                                        cache.indexes.insert(col_key.clone(), idxs);
                                    }
                                    if !cons.is_empty() {
                                        cache.constraints.insert(col_key, cons);
                                    }
                                    view.rebuild_tree(cx);
                                }
                                Err(err) => {
                                    cx.emit(SchemaBrowserEvent::Error(format!(
                                        "Failed to load columns: {err}"
                                    )));
                                    view.rebuild_tree(cx);
                                }
                            }
                        });
                    })
                    .detach();
                }
            }
            _ => {}
        }
    }

    /// Re-trigger lazy loading for any currently expanded nodes on `conn_id` whose cache was cleared.
    fn reload_expanded_nodes(&mut self, conn_id: Uuid, cx: &mut Context<Self>) {
        let prefix = format!("|{conn_id}|");
        let expanded: Vec<String> = self
            .expanded_ids
            .iter()
            .filter(|id| id.contains(&prefix))
            .cloned()
            .collect();
        for node_id in expanded {
            self.maybe_lazy_load(&node_id, cx);
        }
    }

    fn load_databases(&mut self, conn_id: Uuid, pg: Arc<dyn DbConnection>, cx: &mut Context<Self>) {
        let load_key = format!("dbs|{conn_id}");
        if !self.loading_ids.insert(load_key.clone()) {
            return;
        }
        let initial_db = pg.database_name().to_string();
        cx.spawn(async move |this, cx| {
            let res = runtime::run_on_tokio(async move {
                let dbs = pg.list_databases().await?;
                let initial_schemas = pg.list_schemas().await.ok();
                Ok::<_, queryn_core::QuerynError>((dbs, initial_schemas))
            })
            .await;

            let _ = this.update(cx, |view, cx| {
                view.loading_ids.remove(&load_key);
                match res {
                    Ok((dbs, initial_schemas)) => {
                        view.databases.insert(conn_id, dbs);
                        if let Some(schemas) = initial_schemas {
                            view.caches
                                .entry((conn_id, initial_db.clone()))
                                .or_default()
                                .schemas = Some(schemas);
                        }
                        view.reload_expanded_nodes(conn_id, cx);
                        view.rebuild_tree(cx);
                    }
                    Err(err) => {
                        cx.emit(SchemaBrowserEvent::Error(format!(
                            "Failed to load databases: {err}"
                        )));
                        view.rebuild_tree(cx);
                    }
                }
            });
        })
        .detach();
    }

    fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        let Some(conn_id) = self.active_connection_id else {
            self.tree_state
                .update(cx, |s, cx| s.set_items(Vec::new(), cx));
            return;
        };
        if self.server_connection.is_none() {
            self.tree_state
                .update(cx, |s, cx| s.set_items(Vec::new(), cx));
            return;
        }

        let Some(dbs) = self.databases.get(&conn_id) else {
            let loading = vec![
                TreeItem::new(format!("loading|dbs|{conn_id}"), "Loading databases…")
                    .disabled(true),
            ];
            self.tree_state.update(cx, |s, cx| s.set_items(loading, cx));
            return;
        };

        let filter = self.search_input.read(cx).value().trim().to_lowercase();
        let has_schemas = self
            .server_connection
            .as_ref()
            .is_none_or(|c| c.capabilities().has_schemas);
        let object_kinds = self
            .server_connection
            .as_ref()
            .map(|c| c.capabilities().supported_object_kinds())
            .unwrap_or_else(|| ObjectKind::ALL.to_vec());

        let root_items: Vec<TreeItem> = dbs
            .iter()
            .map(|db_name| {
                let db_node_id = format!("db|{conn_id}|{db_name}");
                let db_key = (conn_id, db_name.clone());
                let cache = self.caches.get(&db_key);

                let schema_items: Vec<TreeItem> = if self.loading_ids.contains(&db_node_id) {
                    vec![
                        TreeItem::new(format!("loading|{db_node_id}"), "Connecting & loading…")
                            .disabled(true),
                    ]
                } else {
                    match cache.and_then(|c| c.schemas.as_ref()) {
                        None => vec![
                            TreeItem::new(
                                format!("placeholder|{db_node_id}"),
                                "Expand to load schemas…",
                            )
                            .disabled(true),
                        ],
                        Some(schemas) if schemas.is_empty() => vec![
                            TreeItem::new(format!("empty|{db_node_id}"), "(no schemas)")
                                .disabled(true),
                        ],
                        Some(schemas) => schemas
                            .iter()
                            .flat_map(|schema| {
                                let schema_id = format!("schema|{conn_id}|{db_name}|{}", schema.name);
                                let cat_items: Vec<TreeItem> = object_kinds
                                    .iter()
                                    .copied()
                                    .map(|kind| {
                                        let cat_id = format!(
                                            "cat|{conn_id}|{db_name}|{}|{}",
                                            schema.name,
                                            kind.key()
                                        );
                                        let key = (schema.name.clone(), kind);
                                        let children = if self.loading_ids.contains(&cat_id) {
                                            vec![
                                                TreeItem::new(
                                                    format!("loading|{cat_id}"),
                                                    "Loading…",
                                                )
                                                .disabled(true),
                                            ]
                                        } else if let Some(objs) =
                                            cache.and_then(|c| c.objects.get(&key))
                                        {
                                            if objs.is_empty() {
                                                vec![
                                                    TreeItem::new(
                                                        format!("empty|{cat_id}"),
                                                        "(empty)",
                                                    )
                                                    .disabled(true),
                                                ]
                                            } else {
                                                let filtered: Vec<_> = objs
                                                    .iter()
                                                    .filter(|obj| {
                                                        filter.is_empty()
                                                            || obj
                                                                .name
                                                                .to_lowercase()
                                                                .contains(&filter)
                                                    })
                                                    .collect();
                                                if filtered.is_empty() {
                                                    vec![
                                                        TreeItem::new(
                                                            format!("nomatch|{cat_id}"),
                                                            "(no matches)",
                                                        )
                                                        .disabled(true),
                                                    ]
                                                } else {
                                                    filtered
                                                        .into_iter()
                                                        .map(|obj| {
                                                        let obj_id = format!(
                                                            "obj|{conn_id}|{db_name}|{}|{}|{}",
                                                            obj.schema,
                                                            kind.key(),
                                                            obj.name
                                                        );
                                                        let label =
                                                            if let Some(sig) = &obj.signature {
                                                                format!("{}{sig}", obj.name)
                                                            } else {
                                                                obj.name.clone()
                                                            };
                                                        if kind == ObjectKind::Function {
                                                            TreeItem::new(obj_id, label)
                                                        } else {
                                                            let col_key = (
                                                                obj.schema.clone(),
                                                                obj.name.clone(),
                                                            );
                                                            let obj_children =
                                                                if self.loading_ids.contains(&obj_id)
                                                                {
                                                                    vec![
                                                                        TreeItem::new(
                                                                            format!(
                                                                                "loading|{obj_id}"
                                                                            ),
                                                                            "Loading columns…",
                                                                        )
                                                                        .disabled(true),
                                                                    ]
                                                                } else if let Some(cols) = cache
                                                                    .and_then(|c| {
                                                                        c.columns.get(&col_key)
                                                                    })
                                                                {
                                                                    let mut kids: Vec<TreeItem> =
                                                                        cols.iter()
                                                                            .map(|col| {
                                                                                let col_id = format!(
                                                                                    "col|{conn_id}|{db_name}|{}|{}|{}",
                                                                                    obj.schema,
                                                                                    obj.name,
                                                                                    col.name
                                                                                );
                                                                                TreeItem::new(
                                                                                    col_id,
                                                                                    format!(
                                                                                        "{}  ({})",
                                                                                        col.name,
                                                                                        col.summary()
                                                                                    ),
                                                                                )
                                                                            })
                                                                            .collect();

                                                                    if let Some(idxs) = cache
                                                                        .and_then(|c| {
                                                                            c.indexes.get(&col_key)
                                                                        })
                                                                        && !idxs.is_empty()
                                                                    {
                                                                        let idx_group_id = format!(
                                                                            "idxs|{conn_id}|{db_name}|{}|{}",
                                                                            obj.schema, obj.name
                                                                        );
                                                                        let idx_children: Vec<
                                                                            TreeItem,
                                                                        > = idxs
                                                                            .iter()
                                                                            .map(|idx| {
                                                                                let badge = if idx
                                                                                    .is_primary
                                                                                {
                                                                                    "PK"
                                                                                } else if idx
                                                                                    .is_unique
                                                                                {
                                                                                    "UNIQUE"
                                                                                } else {
                                                                                    "INDEX"
                                                                                };
                                                                                let method_str = if idx.method.is_empty() {
                                                                                    String::new()
                                                                                } else {
                                                                                    format!(" {}", idx.method)
                                                                                };
                                                                                let pred_str = idx
                                                                                    .predicate
                                                                                    .as_ref()
                                                                                    .map(|p| format!(" WHERE {p}"))
                                                                                    .unwrap_or_default();
                                                                                TreeItem::new(
                                                                                    format!(
                                                                                        "idx|{conn_id}|{db_name}|{}|{}|{}",
                                                                                        obj.schema,
                                                                                        obj.name,
                                                                                        idx.name
                                                                                    ),
                                                                                    format!(
                                                                                        "{} [{badge}{method_str}] ({}){pred_str}",
                                                                                        idx.name,
                                                                                        idx.columns
                                                                                            .join(
                                                                                                ", "
                                                                                            )
                                                                                    ),
                                                                                )
                                                                            })
                                                                            .collect();
                                                                        kids.push(
                                                                            TreeItem::new(
                                                                                idx_group_id
                                                                                    .clone(),
                                                                                format!(
                                                                                    "Indexes ({})",
                                                                                    idx_children
                                                                                        .len()
                                                                                ),
                                                                            )
                                                                            .expanded(
                                                                                self.expanded_ids
                                                                                    .contains(
                                                                                        &idx_group_id,
                                                                                    ),
                                                                            )
                                                                            .children(idx_children),
                                                                        );
                                                                    }

                                                                    if let Some(cons) = cache
                                                                        .and_then(|c| {
                                                                            c.constraints
                                                                                .get(&col_key)
                                                                        })
                                                                        && !cons.is_empty()
                                                                    {
                                                                        let con_group_id = format!(
                                                                            "cons|{conn_id}|{db_name}|{}|{}",
                                                                            obj.schema, obj.name
                                                                        );
                                                                        let con_children: Vec<
                                                                            TreeItem,
                                                                        > = cons
                                                                            .iter()
                                                                            .map(|con| {
                                                                                TreeItem::new(
                                                                                    format!(
                                                                                        "con|{conn_id}|{db_name}|{}|{}|{}",
                                                                                        obj.schema,
                                                                                        obj.name,
                                                                                        con.name
                                                                                    ),
                                                                                    format!(
                                                                                        "{} [{}]",
                                                                                        con.name,
                                                                                        con.kind
                                                                                    ),
                                                                                )
                                                                            })
                                                                            .collect();
                                                                        kids.push(
                                                                            TreeItem::new(
                                                                                con_group_id
                                                                                    .clone(),
                                                                                format!(
                                                                                    "Constraints ({})",
                                                                                    con_children
                                                                                        .len()
                                                                                ),
                                                                            )
                                                                            .expanded(
                                                                                self.expanded_ids
                                                                                    .contains(
                                                                                        &con_group_id,
                                                                                    ),
                                                                            )
                                                                            .children(con_children),
                                                                        );
                                                                    }

                                                                    kids
                                                                } else {
                                                                    vec![
                                                                        TreeItem::new(
                                                                            format!(
                                                                                "placeholder|{obj_id}"
                                                                            ),
                                                                            "Expand to load…",
                                                                        )
                                                                        .disabled(true),
                                                                    ]
                                                                };

                                                            TreeItem::new(obj_id.clone(), label)
                                                                .expanded(
                                                                    self.expanded_ids
                                                                        .contains(&obj_id),
                                                                )
                                                                .children(obj_children)
                                                        }
                                                    })
                                                    .collect()
                                                }
                                            }
                                        } else {
                                            vec![
                                                TreeItem::new(
                                                    format!("placeholder|{cat_id}"),
                                                    "Expand to load…",
                                                )
                                                .disabled(true),
                                            ]
                                        };

                                        let count_suffix = cache
                                            .and_then(|c| c.objects.get(&key))
                                            .map(|v| format!(" ({})", v.len()))
                                            .unwrap_or_default();

                                        TreeItem::new(
                                            cat_id.clone(),
                                            format!("{}{count_suffix}", kind.label()),
                                        )
                                        .expanded(self.expanded_ids.contains(&cat_id))
                                        .children(children)
                                    })
                                    .collect();

                                if has_schemas {
                                    vec![
                                        TreeItem::new(schema_id.clone(), schema.name.clone())
                                            .expanded(self.expanded_ids.contains(&schema_id))
                                            .children(cat_items),
                                    ]
                                } else {
                                    // MySQL/MariaDB: database == schema, so show object categories directly under the database.
                                    cat_items
                                }
                            })
                            .collect(),
                    }
                };

                TreeItem::new(db_node_id.clone(), db_name.clone())
                    .expanded(self.expanded_ids.contains(&db_node_id))
                    .children(schema_items)
            })
            .collect();

        self.tree_state
            .update(cx, |state, cx| state.set_items(root_items, cx));
    }
}

fn parse_kind_key(key: &str) -> Option<ObjectKind> {
    match key {
        "tables" => Some(ObjectKind::Table),
        "views" => Some(ObjectKind::View),
        "mviews" => Some(ObjectKind::MaterializedView),
        "functions" => Some(ObjectKind::Function),
        _ => None,
    }
}

impl Render for SchemaBrowserView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let has_conn = self.server_connection.is_some();
        let view_entity = cx.entity().downgrade();
        let active_db_name = self
            .active_connection_id
            .and_then(|id| self.selected_database.get(&id).cloned());

        div()
            .v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                div()
                    .h_flex()
                    .h(px(34.))
                    .px_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Icon::new(IconName::FolderTree)
                                    .size_3p5()
                                    .text_color(theme.primary),
                            )
                            .child(Label::new("Databases & Schema").text_xs().font_semibold()),
                    )
                    .when(has_conn, |el| {
                        el.child(
                            Button::new("refresh-schema")
                                .ghost()
                                .xsmall()
                                .icon(IconName::RefreshCw)
                                .label("Refresh")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refresh(cx);
                                })),
                        )
                    }),
            )
            .when(has_conn, |el| {
                el.child(
                    div()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(Input::new(&self.search_input).small()),
                )
            })
            .child(if !has_conn {
                div()
                    .v_flex()
                    .flex_1()
                    .p_4()
                    .gap_2()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(IconName::Database)
                            .size_6()
                            .text_color(theme.muted_foreground.opacity(0.5)),
                    )
                    .child(
                        Label::new("Connect to a database to browse schemas and objects.")
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    )
                    .into_any_element()
            } else {
                let conn_id = self.active_connection_id;
                let view_for_menu = view_entity.clone();
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        tree(&self.tree_state, move |ix, entry, selected, _, cx| {
                        let depth = entry.depth();
                        let item = entry.item();
                        let id_str = item.id.to_string();
                        let parts: Vec<&str> = id_str.split('|').collect();

                        let chevron_icon = entry.is_folder().then(|| {
                            if entry.is_expanded() {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            }
                        });

                        let theme = cx.theme();
                        let (node_icon, node_icon_color) = match parts.first().copied() {
                            Some("db") => {
                                let is_active = parts.get(2).copied() == active_db_name.as_deref();
                                (
                                    IconName::Database,
                                    if is_active {
                                        theme.success
                                    } else {
                                        theme.primary
                                    },
                                )
                            }
                            Some("schema") => (IconName::Layers, theme.info),
                            Some("cat") => match parts.get(4).copied() {
                                Some("tables") => (IconName::Table2, theme.primary),
                                Some("views") => (IconName::Eye, theme.info),
                                Some("mviews") => (IconName::Layers2, theme.warning),
                                Some("functions") => (IconName::SquareFunction, theme.success),
                                _ => (IconName::Folder, theme.muted_foreground),
                            },
                            Some("obj") => match parts.get(4).copied() {
                                Some("tables") => (IconName::Table, theme.primary),
                                Some("views") => (IconName::Eye, theme.info),
                                Some("mviews") => (IconName::Layers2, theme.warning),
                                Some("functions") => (IconName::SquareFunction, theme.success),
                                _ => (IconName::File, theme.muted_foreground),
                            },
                            Some("cols") => (IconName::Columns3, theme.muted_foreground),
                            Some("col") => {
                                if item.label.contains("[PK]") {
                                    (IconName::KeyRound, theme.warning)
                                } else {
                                    (IconName::Hash, theme.muted_foreground)
                                }
                            }
                            Some("idxs") | Some("idx") => (IconName::Zap, theme.warning),
                            Some("cons") | Some("con") => (IconName::ShieldCheck, theme.info),
                            _ => (IconName::File, theme.muted_foreground),
                        };

                        let db_target: Option<(Uuid, String, bool)> = conn_id.and_then(|cid| {
                            if parts.len() == 3 && parts[0] == "db" {
                                let db = parts[2].to_string();
                                let is_active = active_db_name.as_deref() == Some(db.as_str());
                                Some((cid, db, is_active))
                            } else {
                                None
                            }
                        });

                        let open_table_target: Option<(Uuid, String, String, String)> =
                            conn_id.and_then(|cid| {
                                if parts.len() == 6
                                    && parts[0] == "obj"
                                    && matches!(parts[4], "tables" | "views" | "mviews")
                                {
                                    Some((
                                        cid,
                                        parts[2].to_string(),
                                        parts[3].to_string(),
                                        parts[5].to_string(),
                                    ))
                                } else {
                                    None
                                }
                            });

                        let view_for_db = view_entity.clone();
                        let view_for_open = view_entity.clone();

                        ListItem::new(("schema-item", ix))
                            .selected(selected)
                            .py_1()
                            .px_2()
                            .pl(px(8. + depth as f32 * 14.))
                            .child(
                                div()
                                    .h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .when_some(chevron_icon, |el, chev| {
                                                el.child(
                                                    Icon::new(chev)
                                                        .size_3()
                                                        .flex_none()
                                                        .text_color(cx.theme().muted_foreground),
                                                )
                                            })
                                            .child(
                                                Icon::new(node_icon)
                                                    .size_3p5()
                                                    .flex_none()
                                                    .text_color(node_icon_color),
                                            )
                                            .child(
                                                Label::new(item.label.clone())
                                                    .text_xs()
                                                    .when(entry.is_disabled(), |l| {
                                                        l.text_color(cx.theme().muted_foreground)
                                                    }),
                                            ),
                                    )
                                    .when_some(db_target, |el, (cid, db, is_active)| {
                                        el.child(
                                            Button::new(format!("use-db-{ix}"))
                                                .xsmall()
                                                .when(is_active, |b| b.primary().label("Active"))
                                                .when(!is_active, |b| b.ghost().label("Use"))
                                                .on_click(move |_, _, cx| {
                                                    if let Some(view) = view_for_db.upgrade() {
                                                        view.update(cx, |this, cx| {
                                                            this.use_database(cid, db.clone(), cx);
                                                        });
                                                    }
                                                }),
                                        )
                                    })
                                    .when_some(
                                        open_table_target,
                                        |el, (cid, db, schema, table)| {
                                            el.child(
                                                Button::new(format!("open-tbl-{ix}"))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::ExternalLink)
                                                    .label("Open")
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(view) = view_for_open.upgrade()
                                                        {
                                                            view.update(cx, |this, cx| {
                                                                if let Some(pg) = this
                                                                    .db_connections
                                                                    .get(&(cid, db.clone()))
                                                                    .cloned()
                                                                {
                                                                    cx.emit(
                                                                        SchemaBrowserEvent::OpenTable {
                                                                            connection_id: cid,
                                                                            database: db.clone(),
                                                                            connection: pg,
                                                                            schema: schema.clone(),
                                                                            table: table.clone(),
                                                                        },
                                                                    );
                                                                }
                                                            });
                                                        }
                                                    }),
                                            )
                                        },
                                    ),
                            )
                        })
                        .context_menu(move |_ix, entry, menu, window, cx| {
                            let id_str = entry.item().id.to_string();
                            let parts: Vec<&str> = id_str.split('|').collect();
                            let Some(cid) = conn_id else {
                                return menu;
                            };

                            // Right-click on a Database node.
                            if parts.len() == 3 && parts[0] == "db" {
                                let db = parts[2].to_string();
                                let server_pg = view_for_menu
                                    .upgrade()
                                    .and_then(|v| v.read(cx).server_connection.clone());
                                let v_use = view_for_menu.clone();
                                let v_ref = view_for_menu.clone();
                                let db_use = db.clone();

                                let mut menu = menu.item(
                                    PopupMenuItem::new("Use Database").on_click(move |_, _, cx| {
                                        if let Some(v) = v_use.upgrade() {
                                            v.update(cx, |this, cx| {
                                                this.use_database(cid, db_use.clone(), cx);
                                            });
                                        }
                                    }),
                                );

                                if let Some(pg) = server_pg {
                                    let v_bak = view_for_menu.clone();
                                    let pg_bak = pg.clone();
                                    let db_bak = db.clone();

                                    let v_res = view_for_menu.clone();
                                    let pg_res = pg.clone();
                                    let db_res = db.clone();

                                    let export_db_sub = PopupMenu::build(window, cx, |sub, _, _| {
                                        let v_csv = view_for_menu.clone();
                                        let pg_csv = pg.clone();
                                        let db_csv = db.clone();
                                        let v_json = view_for_menu.clone();
                                        let pg_json = pg.clone();
                                        let db_json = db.clone();

                                        sub.item(
                                            PopupMenuItem::new("Export All Tables to CSV…")
                                                .on_click(move |_, _, cx| {
                                                    if let Some(v) = v_csv.upgrade() {
                                                        v.update(cx, |_, cx| {
                                                            cx.emit(
                                                                SchemaBrowserEvent::ExportDatabase {
                                                                    connection: pg_csv.clone(),
                                                                    database: db_csv.clone(),
                                                                    format: ExportFormat::Csv,
                                                                },
                                                            );
                                                        });
                                                    }
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("Export All Tables to JSON…")
                                                .on_click(move |_, _, cx| {
                                                    if let Some(v) = v_json.upgrade() {
                                                        v.update(cx, |_, cx| {
                                                            cx.emit(
                                                                SchemaBrowserEvent::ExportDatabase {
                                                                    connection: pg_json.clone(),
                                                                    database: db_json.clone(),
                                                                    format: ExportFormat::Json,
                                                                },
                                                            );
                                                        });
                                                    }
                                                }),
                                        )
                                    });

                                    let v_drop = view_for_menu.clone();
                                    let pg_drop = pg.clone();
                                    let db_drop = db.clone();

                                    let v_drop_f = view_for_menu.clone();
                                    let pg_drop_f = pg.clone();
                                    let db_drop_f = db.clone();

                                    let v_cdb = view_for_menu.clone();
                                    let pg_cdb = pg.clone();
                                    let v_cs = view_for_menu.clone();
                                    let db_cs = db.clone();
                                    let pg_cs = view_for_menu
                                        .upgrade()
                                        .and_then(|v| {
                                            v.read(cx).db_connections.get(&(cid, db.clone())).cloned()
                                        })
                                        .unwrap_or_else(|| pg.clone());

                                    menu = menu
                                        .separator()
                                        .item(PopupMenuItem::new("Create Database…").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_cdb.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(
                                                            SchemaBrowserEvent::CreateDatabaseRequested {
                                                                connection: pg_cdb.clone(),
                                                            },
                                                        );
                                                    });
                                                }
                                            },
                                        ))
                                        .item(PopupMenuItem::new("Create Schema…").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_cs.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(
                                                            SchemaBrowserEvent::CreateSchemaRequested {
                                                                connection: pg_cs.clone(),
                                                                database: db_cs.clone(),
                                                            },
                                                        );
                                                    });
                                                }
                                            },
                                        ))
                                        .separator()
                                        .item(PopupMenuItem::new("Backup…").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_bak.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(
                                                            SchemaBrowserEvent::BackupDatabase {
                                                                connection: pg_bak.clone(),
                                                                database: db_bak.clone(),
                                                            },
                                                        );
                                                    });
                                                }
                                            },
                                        ))
                                        .item(PopupMenuItem::new("Restore…").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_res.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(
                                                            SchemaBrowserEvent::RestoreDatabase {
                                                                connection: pg_res.clone(),
                                                                database: db_res.clone(),
                                                            },
                                                        );
                                                    });
                                                }
                                            },
                                        ))
                                        .item(PopupMenuItem::submenu("Export Data", export_db_sub))
                                        .separator()
                                        .item(PopupMenuItem::new("Drop Database…").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_drop.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(
                                                            SchemaBrowserEvent::DropDatabaseRequested {
                                                                connection_id: cid,
                                                                connection: pg_drop.clone(),
                                                                database: db_drop.clone(),
                                                                force: false,
                                                            },
                                                        );
                                                    });
                                                }
                                            },
                                        ))
                                        .item(
                                            PopupMenuItem::new("Drop Database (Force)…").on_click(
                                                move |_, _, cx| {
                                                    if let Some(v) = v_drop_f.upgrade() {
                                                        v.update(cx, |_, cx| {
                                                            cx.emit(
                                                                SchemaBrowserEvent::DropDatabaseRequested {
                                                                    connection_id: cid,
                                                                    connection: pg_drop_f.clone(),
                                                                    database: db_drop_f.clone(),
                                                                    force: true,
                                                                },
                                                            );
                                                        });
                                                    }
                                                },
                                            ),
                                        );
                                }

                                return menu.separator().item(
                                    PopupMenuItem::new("Refresh").on_click(move |_, _, cx| {
                                        if let Some(v) = v_ref.upgrade() {
                                            v.update(cx, |this, cx| this.refresh(cx));
                                        }
                                    }),
                                );
                            }

                            // Right-click on a Schema node -> View Schema ERD, Truncate All Tables, Refresh.
                            if parts.len() == 4 && parts[0] == "schema" {
                                let db = parts[2].to_string();
                                let schema = parts[3].to_string();
                                let pg_opt = view_for_menu.upgrade().and_then(|v| {
                                    v.read(cx).db_connections.get(&(cid, db.clone())).cloned()
                                });
                                let v_erd = view_for_menu.clone();
                                let v_trunc = view_for_menu.clone();
                                let v_drop_s = view_for_menu.clone();
                                let v_ref = view_for_menu.clone();
                                let menu = if let Some(pg) = pg_opt {
                                    let pg_trunc = pg.clone();
                                    let schema_trunc = schema.clone();
                                    let pg_drop_s = pg.clone();
                                    let schema_drop_s = schema.clone();
                                    menu.item(PopupMenuItem::new("View Schema ERD").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_erd.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(SchemaBrowserEvent::ViewErd {
                                                        connection: pg.clone(),
                                                        database: db.clone(),
                                                        schema: schema.clone(),
                                                        focus_table: None,
                                                    });
                                                });
                                            }
                                        },
                                    ))
                                    .separator()
                                    .item(PopupMenuItem::new("Truncate All Tables…").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_trunc.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(
                                                        SchemaBrowserEvent::ConfirmDestructiveDdl {
                                                            connection: pg_trunc.clone(),
                                                            kind: DestructiveDdlKind::TruncateAllTables {
                                                                schema: schema_trunc.clone(),
                                                                restart_identity: true,
                                                                cascade: true,
                                                            },
                                                            refresh_after: false,
                                                        },
                                                    );
                                                });
                                            }
                                        },
                                    ))
                                    .item(PopupMenuItem::new("Drop Schema…").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_drop_s.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(
                                                        SchemaBrowserEvent::ConfirmDestructiveDdl {
                                                            connection: pg_drop_s.clone(),
                                                            kind: DestructiveDdlKind::DropSchema {
                                                                schema: schema_drop_s.clone(),
                                                                cascade: false,
                                                            },
                                                            refresh_after: true,
                                                        },
                                                    );
                                                });
                                            }
                                        },
                                    ))
                                    .separator()
                                } else {
                                    menu
                                };
                                return menu.item(PopupMenuItem::new("Refresh").on_click(
                                    move |_, _, cx| {
                                        if let Some(v) = v_ref.upgrade() {
                                            v.update(cx, |this, cx| this.refresh(cx));
                                        }
                                    },
                                ));
                            }

                            // Right-click on a Category folder node (Tables, Views, Materialized Views, Functions).
                            if parts.len() == 5 && parts[0] == "cat" {
                                let db = parts[2].to_string();
                                let schema = parts[3].to_string();
                                let kind_key = parts[4].to_string();
                                let pg_opt = view_for_menu.upgrade().and_then(|v| {
                                    v.read(cx).db_connections.get(&(cid, db.clone())).cloned()
                                });
                                let q_schema = quote_ident(&schema);

                                let emit_cat_sql = |v: WeakEntity<SchemaBrowserView>,
                                                    pg: Arc<dyn DbConnection>,
                                                    db: String,
                                                    title: String,
                                                    sql: String,
                                                    auto_run: bool| {
                                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                        if let Some(view) = v.upgrade() {
                                            view.update(cx, |_, cx| {
                                                cx.emit(SchemaBrowserEvent::OpenSqlTab {
                                                    connection_id: cid,
                                                    database: db.clone(),
                                                    connection: pg.clone(),
                                                    title: title.clone(),
                                                    sql: sql.clone(),
                                                    auto_run,
                                                });
                                            });
                                        }
                                    }
                                };

                                let v_ref = view_for_menu.clone();
                                if let Some(pg) = pg_opt {
                                    let create_sub = PopupMenu::build(window, cx, |sub, _, _| {
                                        if kind_key == "tables" {
                                            let v_ct = view_for_menu.clone();
                                            let pg_ct = pg.clone();
                                            let db_ct = db.clone();
                                            let schema_ct = schema.clone();
                                            sub.item(PopupMenuItem::new("Table…").on_click(
                                                move |_, _, cx| {
                                                    if let Some(view) = v_ct.upgrade() {
                                                        view.update(cx, |_, cx| {
                                                            cx.emit(
                                                                SchemaBrowserEvent::CreateTableRequested {
                                                                    connection_id: cid,
                                                                    database: db_ct.clone(),
                                                                    connection: pg_ct.clone(),
                                                                    schema: schema_ct.clone(),
                                                                },
                                                            );
                                                        });
                                                    }
                                                },
                                            ))
                                        } else {
                                            let (create_label, create_title, create_sql) =
                                                match kind_key.as_str() {
                                                    "views" => (
                                                        "View…",
                                                        format!("Create View ({schema})"),
                                                        format!(
                                                            "CREATE OR REPLACE VIEW {q_schema}.\"new_view\" AS\nSELECT\n    1 AS id;\n"
                                                        ),
                                                    ),
                                                    "mviews" => (
                                                        "Materialized View…",
                                                        format!("Create MView ({schema})"),
                                                        format!(
                                                            "CREATE MATERIALIZED VIEW {q_schema}.\"new_mview\" AS\nSELECT\n    1 AS id\nWITH DATA;\n"
                                                        ),
                                                    ),
                                                    _ => (
                                                        "Function…",
                                                        format!("Create Function ({schema})"),
                                                        format!(
                                                            "CREATE OR REPLACE FUNCTION {q_schema}.\"new_function\"()\nRETURNS void\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    -- function body\nEND;\n$$;\n"
                                                        ),
                                                    ),
                                                };
                                            sub.item(PopupMenuItem::new(create_label).on_click(
                                                emit_cat_sql(
                                                    view_for_menu.clone(),
                                                    pg.clone(),
                                                    db.clone(),
                                                    create_title,
                                                    create_sql,
                                                    false,
                                                ),
                                            ))
                                        }
                                    });

                                    let is_tables_cat = kind_key == "tables";
                                    let v_trunc = view_for_menu.clone();
                                    let pg_trunc = pg.clone();
                                    let schema_trunc = schema.clone();

                                    return menu
                                        .item(PopupMenuItem::submenu("Create", create_sub))
                                        .item(PopupMenuItem::new("Refresh").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_ref.upgrade() {
                                                    v.update(cx, |this, cx| this.refresh(cx));
                                                }
                                            },
                                        ))
                                        .separator()
                                        .item(PopupMenuItem::new("Query Tool").on_click(
                                            emit_cat_sql(
                                                view_for_menu.clone(),
                                                pg.clone(),
                                                db.clone(),
                                                format!("{db} Query"),
                                                String::new(),
                                                false,
                                            ),
                                        ))
                                        .when(is_tables_cat, |menu| {
                                            menu.separator().item(
                                                PopupMenuItem::new("Truncate All Tables…").on_click(
                                                    move |_, _, cx| {
                                                        if let Some(v) = v_trunc.upgrade() {
                                                            v.update(cx, |_, cx| {
                                                                cx.emit(
                                                                    SchemaBrowserEvent::ConfirmDestructiveDdl {
                                                                        connection: pg_trunc.clone(),
                                                                        kind: DestructiveDdlKind::TruncateAllTables {
                                                                            schema: schema_trunc.clone(),
                                                                            restart_identity: true,
                                                                            cascade: true,
                                                                        },
                                                                        refresh_after: false,
                                                                    },
                                                                );
                                                            });
                                                        }
                                                    },
                                                ),
                                            )
                                        });
                                }

                                return menu.item(PopupMenuItem::new("Refresh").on_click(
                                    move |_, _, cx| {
                                        if let Some(v) = v_ref.upgrade() {
                                            v.update(cx, |this, cx| this.refresh(cx));
                                        }
                                    },
                                ));
                            }

                            // Right-click on an Index node -> View DDL / Drop Index.
                            if parts.len() == 6 && parts[0] == "idx" {
                                let db = parts[2].to_string();
                                let schema = parts[3].to_string();
                                let idx_name = parts[5].to_string();
                                let pg_opt = view_for_menu.upgrade().and_then(|v| {
                                    v.read(cx).db_connections.get(&(cid, db.clone())).cloned()
                                });
                                if let Some(pg) = pg_opt {
                                    let v_ddl = view_for_menu.clone();
                                    let pg_ddl = pg.clone();
                                    let db_ddl = db.clone();
                                    let s_ddl = schema.clone();
                                    let n_ddl = idx_name.clone();

                                    let v_drop = view_for_menu.clone();
                                    let pg_drop = pg.clone();
                                    let s_drop = schema.clone();
                                    let n_drop = idx_name.clone();

                                    return menu
                                        .item(PopupMenuItem::new("View DDL").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_ddl.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(SchemaBrowserEvent::ViewDdl {
                                                            connection_id: cid,
                                                            database: db_ddl.clone(),
                                                            connection: pg_ddl.clone(),
                                                            kind: "index".into(),
                                                            schema: s_ddl.clone(),
                                                            name: n_ddl.clone(),
                                                        });
                                                    });
                                                }
                                            },
                                        ))
                                        .separator()
                                        .item(PopupMenuItem::new("Drop Index…").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_drop.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(
                                                            SchemaBrowserEvent::ConfirmDestructiveDdl {
                                                                connection: pg_drop.clone(),
                                                                kind: DestructiveDdlKind::DropRelation {
                                                                    schema: s_drop.clone(),
                                                                    name: n_drop.clone(),
                                                                    sql_kind: "INDEX".into(),
                                                                    cascade: false,
                                                                },
                                                                refresh_after: true,
                                                            },
                                                        );
                                                    });
                                                }
                                            },
                                        ));
                                }
                                return menu;
                            }

                            // Right-click on a Function node -> View DDL.
                            if parts.len() == 6 && parts[0] == "obj" && parts[4] == "functions" {
                                let db = parts[2].to_string();
                                let schema = parts[3].to_string();
                                let fn_name = parts[5].to_string();
                                let pg_opt = view_for_menu.upgrade().and_then(|v| {
                                    v.read(cx).db_connections.get(&(cid, db.clone())).cloned()
                                });
                                if let Some(pg) = pg_opt {
                                    let v_ddl = view_for_menu.clone();
                                    return menu.item(PopupMenuItem::new("View DDL").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_ddl.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(SchemaBrowserEvent::ViewDdl {
                                                        connection_id: cid,
                                                        database: db.clone(),
                                                        connection: pg.clone(),
                                                        kind: "function".into(),
                                                        schema: schema.clone(),
                                                        name: fn_name.clone(),
                                                    });
                                                });
                                            }
                                        },
                                    ));
                                }
                                return menu;
                            }

                            // Right-click on a Table / View / Materialized View node.
                            if parts.len() != 6
                                || parts[0] != "obj"
                                || !matches!(parts[4], "tables" | "views" | "mviews")
                            {
                                return menu;
                            }

                            let db = parts[2].to_string();
                            let schema = parts[3].to_string();
                            let kind_key = parts[4].to_string();
                            let table = parts[5].to_string();
                            let is_table = kind_key == "tables";
                            let obj_kind_sql = match kind_key.as_str() {
                                "views" => "VIEW",
                                "mviews" => "MATERIALIZED VIEW",
                                _ => "TABLE",
                            };

                            let q_schema = quote_ident(&schema);
                            let q_table = quote_ident(&table);
                            let qualified = format!("{q_schema}.{q_table}");

                            let (pg_opt, cached_cols) = view_for_menu
                                .upgrade()
                                .map(|v| {
                                    let r = v.read(cx);
                                    let pg = r.db_connections.get(&(cid, db.clone())).cloned();
                                    let cols: Vec<String> = r
                                        .caches
                                        .get(&(cid, db.clone()))
                                        .and_then(|c| c.columns.get(&(schema.clone(), table.clone())))
                                        .map(|list| list.iter().map(|col| col.name.clone()).collect())
                                        .unwrap_or_default();
                                    (pg, cols)
                                })
                                .unwrap_or((None, Vec::new()));

                            let Some(pg) = pg_opt else {
                                return menu;
                            };

                            let emit_sql = |v: WeakEntity<SchemaBrowserView>,
                                            pg: Arc<dyn DbConnection>,
                                            db: String,
                                            title: String,
                                            sql: String,
                                            auto_run: bool| {
                                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    if let Some(view) = v.upgrade() {
                                        view.update(cx, |_, cx| {
                                            cx.emit(SchemaBrowserEvent::OpenSqlTab {
                                                connection_id: cid,
                                                database: db.clone(),
                                                connection: pg.clone(),
                                                title: title.clone(),
                                                sql: sql.clone(),
                                                auto_run,
                                            });
                                        });
                                    }
                                }
                            };

                            // Build Export submenu.
                            let export_sub = PopupMenu::build(window, cx, |sub, _, _| {
                                let v_csv = view_for_menu.clone();
                                let pg_csv = pg.clone();
                                let s_csv = schema.clone();
                                let t_csv = table.clone();

                                let v_json = view_for_menu.clone();
                                let pg_json = pg.clone();
                                let s_json = schema.clone();
                                let t_json = table.clone();

                                sub.item(PopupMenuItem::new("Export to CSV…").on_click(
                                    move |_, _, cx| {
                                        if let Some(v) = v_csv.upgrade() {
                                            v.update(cx, |_, cx| {
                                                cx.emit(SchemaBrowserEvent::ExportTable {
                                                    connection: pg_csv.clone(),
                                                    schema: s_csv.clone(),
                                                    table: t_csv.clone(),
                                                    format: ExportFormat::Csv,
                                                });
                                            });
                                        }
                                    },
                                ))
                                .item(PopupMenuItem::new("Export to JSON…").on_click(
                                    move |_, _, cx| {
                                        if let Some(v) = v_json.upgrade() {
                                            v.update(cx, |_, cx| {
                                                cx.emit(SchemaBrowserEvent::ExportTable {
                                                    connection: pg_json.clone(),
                                                    schema: s_json.clone(),
                                                    table: t_json.clone(),
                                                    format: ExportFormat::Json,
                                                });
                                            });
                                        }
                                    },
                                ))
                            });

                            // Build SQL Scripts submenu.
                            let select_sql = format!("SELECT *\nFROM {qualified}\nLIMIT 100;");
                            let insert_sql = if cached_cols.is_empty() {
                                format!("INSERT INTO {qualified} (column1, column2)\nVALUES (val1, val2);")
                            } else {
                                let cols_list = cached_cols
                                    .iter()
                                    .map(|c| quote_ident(c))
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                let vals_list = cached_cols
                                    .iter()
                                    .map(|c| format!("/* {c} */ NULL"))
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                format!("INSERT INTO {qualified} ({cols_list})\nVALUES ({vals_list});")
                            };
                            let update_sql = if cached_cols.is_empty() {
                                format!("UPDATE {qualified}\nSET column1 = value1\nWHERE id = 1;")
                            } else {
                                let sets = cached_cols
                                    .iter()
                                    .take(5)
                                    .map(|c| format!("    {} = NULL", quote_ident(c)))
                                    .collect::<Vec<_>>()
                                    .join(",\n");
                                format!("UPDATE {qualified}\nSET\n{sets}\nWHERE /* condition */;")
                            };
                            let delete_sql =
                                format!("DELETE FROM {qualified}\nWHERE /* condition */;");

                            let scripts_sub = PopupMenu::build(window, cx, |sub, _, _| {
                                sub.item(
                                    PopupMenuItem::new("SELECT Top 100").on_click(emit_sql(
                                        view_for_menu.clone(),
                                        pg.clone(),
                                        db.clone(),
                                        format!("SELECT {table}"),
                                        select_sql,
                                        true,
                                    )),
                                )
                                .item(PopupMenuItem::new("INSERT Script").on_click(emit_sql(
                                    view_for_menu.clone(),
                                    pg.clone(),
                                    db.clone(),
                                    format!("INSERT {table}"),
                                    insert_sql,
                                    false,
                                )))
                                .item(PopupMenuItem::new("UPDATE Script").on_click(emit_sql(
                                    view_for_menu.clone(),
                                    pg.clone(),
                                    db.clone(),
                                    format!("UPDATE {table}"),
                                    update_sql,
                                    false,
                                )))
                                .item(PopupMenuItem::new("DELETE Script").on_click(emit_sql(
                                    view_for_menu.clone(),
                                    pg.clone(),
                                    db.clone(),
                                    format!("DELETE {table}"),
                                    delete_sql,
                                    false,
                                )))
                            });

                            let v_view_data = view_for_menu.clone();
                            let pg_view_data = pg.clone();
                            let db_view_data = db.clone();
                            let s_view_data = schema.clone();
                            let t_view_data = table.clone();

                            let count_sql = format!("SELECT COUNT(*) AS row_count FROM {qualified};");
                            let esc_schema = schema.replace('\'', "''");
                            let esc_table = table.replace('\'', "''");
                            let structure_sql = format!(
                                "SELECT a.attname AS column_name,\n\
                                       pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type,\n\
                                       NOT a.attnotnull AS is_nullable,\n\
                                       pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_value\n\
                                FROM pg_catalog.pg_attribute a\n\
                                JOIN pg_catalog.pg_class c ON c.oid = a.attrelid\n\
                                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n\
                                LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum\n\
                                WHERE n.nspname = '{esc_schema}'\n\
                                  AND c.relname = '{esc_table}'\n\
                                  AND a.attnum > 0\n\
                                  AND NOT a.attisdropped\n\
                                ORDER BY a.attnum;"
                            );

                            let copy_name = table.clone();
                            let copy_qualified = qualified.clone();

                            let mut menu = menu
                                .item(PopupMenuItem::new("View Data").on_click(move |_, _, cx| {
                                    if let Some(v) = v_view_data.upgrade() {
                                        v.update(cx, |_, cx| {
                                            cx.emit(SchemaBrowserEvent::OpenTable {
                                                connection_id: cid,
                                                database: db_view_data.clone(),
                                                connection: pg_view_data.clone(),
                                                schema: s_view_data.clone(),
                                                table: t_view_data.clone(),
                                            });
                                        });
                                    }
                                }))
                                .item(PopupMenuItem::new("View DDL").on_click({
                                    let v_ddl = view_for_menu.clone();
                                    let pg_ddl = pg.clone();
                                    let db_ddl = db.clone();
                                    let s_ddl = schema.clone();
                                    let t_ddl = table.clone();
                                    let ddl_kind = match kind_key.as_str() {
                                        "views" => "view",
                                        "mviews" => "mview",
                                        _ => "table",
                                    }
                                    .to_string();
                                    move |_, _, cx| {
                                        if let Some(v) = v_ddl.upgrade() {
                                            v.update(cx, |_, cx| {
                                                cx.emit(SchemaBrowserEvent::ViewDdl {
                                                    connection_id: cid,
                                                    database: db_ddl.clone(),
                                                    connection: pg_ddl.clone(),
                                                    kind: ddl_kind.clone(),
                                                    schema: s_ddl.clone(),
                                                    name: t_ddl.clone(),
                                                });
                                            });
                                        }
                                    }
                                }))
                                .when(kind_key == "mviews", |menu| {
                                    let v_rmv = view_for_menu.clone();
                                    let pg_rmv = pg.clone();
                                    let q_rmv = qualified.clone();
                                    let v_rmvc = view_for_menu.clone();
                                    let pg_rmvc = pg.clone();
                                    let q_rmvc = qualified.clone();
                                    menu.item(
                                        PopupMenuItem::new("Refresh Materialized View").on_click(
                                            move |_, _, cx| {
                                                if let Some(v) = v_rmv.upgrade() {
                                                    v.update(cx, |_, cx| {
                                                        cx.emit(SchemaBrowserEvent::RunSimpleDdl {
                                                            connection: pg_rmv.clone(),
                                                            title: "Materialized View Refreshed"
                                                                .into(),
                                                            sql: format!(
                                                                "REFRESH MATERIALIZED VIEW {q_rmv};"
                                                            ),
                                                            refresh_after: false,
                                                        });
                                                    });
                                                }
                                            },
                                        ),
                                    )
                                    .item(
                                        PopupMenuItem::new(
                                            "Refresh Materialized View (Concurrently)",
                                        )
                                        .on_click(move |_, _, cx| {
                                            if let Some(v) = v_rmvc.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(SchemaBrowserEvent::RunSimpleDdl {
                                                        connection: pg_rmvc.clone(),
                                                        title: "Materialized View Refreshed"
                                                            .into(),
                                                        sql: format!(
                                                            "REFRESH MATERIALIZED VIEW CONCURRENTLY {q_rmvc};"
                                                        ),
                                                        refresh_after: false,
                                                    });
                                                });
                                            }
                                        }),
                                    )
                                })
                                .item(PopupMenuItem::new("View Structure").on_click(emit_sql(
                                    view_for_menu.clone(),
                                    pg.clone(),
                                    db.clone(),
                                    format!("Structure: {table}"),
                                    structure_sql,
                                    true,
                                )))
                                .item(PopupMenuItem::new("Count Rows").on_click(emit_sql(
                                    view_for_menu.clone(),
                                    pg.clone(),
                                    db.clone(),
                                    format!("Count: {table}"),
                                    count_sql,
                                    true,
                                )))
                                .item(PopupMenuItem::new("Query Tool").on_click(emit_sql(
                                    view_for_menu.clone(),
                                    pg.clone(),
                                    db.clone(),
                                    format!("{db} Query"),
                                    String::new(),
                                    false,
                                )))
                                .when(is_table, |menu| {
                                    let v_erd = view_for_menu.clone();
                                    let pg_erd = pg.clone();
                                    let db_erd = db.clone();
                                    let s_erd = schema.clone();
                                    let t_erd = table.clone();
                                    menu.item(PopupMenuItem::new("View ERD").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_erd.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(SchemaBrowserEvent::ViewErd {
                                                        connection: pg_erd.clone(),
                                                        database: db_erd.clone(),
                                                        schema: s_erd.clone(),
                                                        focus_table: Some(t_erd.clone()),
                                                    });
                                                });
                                            }
                                        },
                                    ))
                                })
                                .separator()
                                .item(PopupMenuItem::submenu("Export Data", export_sub))
                                .item(PopupMenuItem::submenu("Scripts", scripts_sub))
                                .separator()
                                .item(PopupMenuItem::new("Copy Name").on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_name.clone(),
                                    ));
                                }))
                                .item(PopupMenuItem::new("Copy Qualified Name").on_click(
                                    move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_qualified.clone(),
                                        ));
                                    },
                                ))
                                .separator();

                            if is_table {
                                let v_alt = view_for_menu.clone();
                                let pg_alt = pg.clone();
                                let s_alt = schema.clone();
                                let t_alt = table.clone();

                                let v_ren = view_for_menu.clone();
                                let pg_ren = pg.clone();
                                let s_ren = schema.clone();
                                let t_ren = table.clone();

                                let v_dup = view_for_menu.clone();
                                let pg_dup = pg.clone();
                                let s_dup = schema.clone();
                                let t_dup = table.clone();

                                let v_idx = view_for_menu.clone();
                                let pg_idx = pg.clone();
                                let s_idx = schema.clone();
                                let t_idx = table.clone();

                                let v_tr = view_for_menu.clone();
                                let pg_tr = pg.clone();
                                let s_tr = schema.clone();
                                let t_tr = table.clone();
                                menu = menu
                                    .item(PopupMenuItem::new("Alter Table…").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_alt.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(
                                                        SchemaBrowserEvent::AlterTableRequested {
                                                            connection: pg_alt.clone(),
                                                            schema: s_alt.clone(),
                                                            table: t_alt.clone(),
                                                        },
                                                    );
                                                });
                                            }
                                        },
                                    ))
                                    .item(PopupMenuItem::new("Rename Table…").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_ren.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(
                                                        SchemaBrowserEvent::RenameTableRequested {
                                                            connection: pg_ren.clone(),
                                                            schema: s_ren.clone(),
                                                            table: t_ren.clone(),
                                                        },
                                                    );
                                                });
                                            }
                                        },
                                    ))
                                    .item(PopupMenuItem::new("Duplicate Table…").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_dup.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(
                                                        SchemaBrowserEvent::DuplicateTableRequested {
                                                            connection: pg_dup.clone(),
                                                            schema: s_dup.clone(),
                                                            table: t_dup.clone(),
                                                        },
                                                    );
                                                });
                                            }
                                        },
                                    ))
                                    .item(PopupMenuItem::new("Create Index…").on_click(
                                        move |_, _, cx| {
                                            if let Some(v) = v_idx.upgrade() {
                                                v.update(cx, |_, cx| {
                                                    cx.emit(
                                                        SchemaBrowserEvent::CreateIndexRequested {
                                                            connection: pg_idx.clone(),
                                                            schema: s_idx.clone(),
                                                            table: t_idx.clone(),
                                                        },
                                                    );
                                                });
                                            }
                                        },
                                    ))
                                    .separator()
                                    .item(PopupMenuItem::new("Truncate…").on_click(
                                    move |_, _, cx| {
                                        if let Some(v) = v_tr.upgrade() {
                                            v.update(cx, |_, cx| {
                                                cx.emit(
                                                    SchemaBrowserEvent::ConfirmDestructiveDdl {
                                                        connection: pg_tr.clone(),
                                                        kind: DestructiveDdlKind::TruncateTable {
                                                            schema: s_tr.clone(),
                                                            table: t_tr.clone(),
                                                            restart_identity: false,
                                                            cascade: false,
                                                        },
                                                        refresh_after: false,
                                                    },
                                                );
                                            });
                                        }
                                    },
                                ));
                            }

                            let v_drop = view_for_menu.clone();
                            let pg_drop = pg.clone();
                            let s_drop = schema.clone();
                            let t_drop = table.clone();
                            let kind_drop = obj_kind_sql.to_string();

                            let v_refresh = view_for_menu.clone();

                            menu.item(PopupMenuItem::new("Drop…").on_click(move |_, _, cx| {
                                if let Some(v) = v_drop.upgrade() {
                                    v.update(cx, |_, cx| {
                                        cx.emit(SchemaBrowserEvent::ConfirmDestructiveDdl {
                                            connection: pg_drop.clone(),
                                            kind: DestructiveDdlKind::DropRelation {
                                                schema: s_drop.clone(),
                                                name: t_drop.clone(),
                                                sql_kind: kind_drop.clone(),
                                                cascade: false,
                                            },
                                            refresh_after: true,
                                        });
                                    });
                                }
                            }))
                            .separator()
                            .item(PopupMenuItem::new("Refresh").on_click(move |_, _, cx| {
                                if let Some(v) = v_refresh.upgrade() {
                                    v.update(cx, |this, cx| this.refresh(cx));
                                }
                            }))
                        }),
                    )
                    .into_any_element()
            })
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}
