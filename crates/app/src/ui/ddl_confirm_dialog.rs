//! Shared destructive-action confirmation modal (`DdlConfirmDialog`):
//! - Shows the exact live-generated SQL with a Copy SQL button.
//! - Fetches and lists dependent objects via `pg_depend` (when applicable).
//! - Requires typing the object name for DROP DATABASE / DROP SCHEMA / DROP TABLE.
//! - Provides explicit `CASCADE` / `RESTART IDENTITY` / `WITH (FORCE)` toggles.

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
use queryn_core::DbConnection;

use crate::runtime;

/// Configuration for a destructive DDL operation shown in [`DdlConfirmDialog`].
#[derive(Clone, Debug)]
pub enum DestructiveDdlKind {
    DropDatabase {
        database: String,
        force: bool,
    },
    DropSchema {
        schema: String,
        cascade: bool,
    },
    DropRelation {
        schema: String,
        name: String,
        /// `"TABLE"`, `"VIEW"`, `"MATERIALIZED VIEW"`, or `"INDEX"`.
        sql_kind: String,
        cascade: bool,
    },
    TruncateTable {
        schema: String,
        table: String,
        restart_identity: bool,
        cascade: bool,
    },
    TruncateAllTables {
        schema: String,
        restart_identity: bool,
        cascade: bool,
    },
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

impl DestructiveDdlKind {
    pub fn title(&self) -> String {
        match self {
            Self::DropDatabase { database, .. } => format!("Drop Database \"{database}\""),
            Self::DropSchema { schema, .. } => format!("Drop Schema \"{schema}\""),
            Self::DropRelation {
                sql_kind, name, ..
            } => format!("Drop {sql_kind} \"{name}\""),
            Self::TruncateTable { table, .. } => format!("Truncate Table \"{table}\""),
            Self::TruncateAllTables { schema, .. } => {
                format!("Truncate All Tables in \"{schema}\"")
            }
        }
    }

    pub fn description(&self) -> String {
        match self {
            Self::DropDatabase { database, .. } => format!(
                "Permanently delete database \"{database}\" and all of its data. This cannot be undone."
            ),
            Self::DropSchema { schema, .. } => format!(
                "Permanently drop schema \"{schema}\". Enable CASCADE to also drop all contained objects."
            ),
            Self::DropRelation {
                sql_kind,
                schema,
                name,
                ..
            } => format!(
                "Permanently drop {sql_kind} \"{schema}\".\"{name}\". This cannot be undone."
            ),
            Self::TruncateTable { schema, table, .. } => format!(
                "Remove all rows from \"{schema}\".\"{table}\". This cannot be undone."
            ),
            Self::TruncateAllTables { schema, .. } => format!(
                "Remove all rows from every table in schema \"{schema}\". This cannot be undone."
            ),
        }
    }

    /// Object name the user must type to unlock confirmation (for high-impact DROPs).
    pub fn required_confirm_name(&self) -> Option<&str> {
        match self {
            Self::DropDatabase { database, .. } => Some(database.as_str()),
            Self::DropSchema { schema, .. } => Some(schema.as_str()),
            Self::DropRelation {
                sql_kind, name, ..
            } if sql_kind == "TABLE" => Some(name.as_str()),
            _ => None,
        }
    }

    /// `(schema, Option<relation_name>)` to query `pg_depend` for, if applicable.
    pub fn depend_lookup(&self) -> Option<(String, Option<String>)> {
        match self {
            Self::DropSchema { schema, .. } => Some((schema.clone(), None)),
            Self::DropRelation { schema, name, .. } => Some((schema.clone(), Some(name.clone()))),
            _ => None,
        }
    }

    pub fn generate_sql(&self) -> String {
        match self {
            Self::DropDatabase { database, force } => {
                let q = quote_ident(database);
                if *force {
                    format!("DROP DATABASE {q} WITH (FORCE);")
                } else {
                    format!("DROP DATABASE {q};")
                }
            }
            Self::DropSchema { schema, cascade } => {
                let q = quote_ident(schema);
                let mode = if *cascade { "CASCADE" } else { "RESTRICT" };
                format!("DROP SCHEMA {q} {mode};")
            }
            Self::DropRelation {
                schema,
                name,
                sql_kind,
                cascade,
            } => {
                let qualified = format!("{}.{}", quote_ident(schema), quote_ident(name));
                let mode = if *cascade { "CASCADE" } else { "RESTRICT" };
                format!("DROP {sql_kind} {qualified} {mode};")
            }
            Self::TruncateTable {
                schema,
                table,
                restart_identity,
                cascade,
            } => {
                let qualified = format!("{}.{}", quote_ident(schema), quote_ident(table));
                let ident_mode = if *restart_identity {
                    "RESTART IDENTITY"
                } else {
                    "CONTINUE IDENTITY"
                };
                let fk_mode = if *cascade { "CASCADE" } else { "RESTRICT" };
                format!("TRUNCATE TABLE {qualified} {ident_mode} {fk_mode};")
            }
            Self::TruncateAllTables {
                schema,
                restart_identity,
                cascade,
            } => {
                let esc = schema.replace('\'', "''");
                let ident_mode = if *restart_identity {
                    "RESTART IDENTITY"
                } else {
                    "CONTINUE IDENTITY"
                };
                let fk_mode = if *cascade { "CASCADE" } else { "RESTRICT" };
                format!(
                    "DO $$\n\
                     DECLARE\n\
                         tbls TEXT;\n\
                     BEGIN\n\
                         SELECT string_agg(format('%I.%I', schemaname, tablename), ', ')\n\
                         INTO tbls\n\
                         FROM pg_catalog.pg_tables\n\
                         WHERE schemaname = '{esc}';\n\
                         IF tbls IS NOT NULL THEN\n\
                             EXECUTE 'TRUNCATE TABLE ' || tbls || ' {ident_mode} {fk_mode}';\n\
                         END IF;\n\
                     END $$;"
                )
            }
        }
    }
}

pub type OnConfirmDdl = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub struct DdlConfirmDialog {
    kind: DestructiveDdlKind,
    dependents_loading: bool,
    dependents: Vec<String>,
    confirm_input: Entity<InputState>,
    on_confirm: OnConfirmDdl,
}

impl DdlConfirmDialog {
    fn new(
        connection: Option<Arc<dyn DbConnection>>,
        kind: DestructiveDdlKind,
        on_confirm: OnConfirmDdl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = kind
            .required_confirm_name()
            .map(|n| format!("Type \"{n}\" to confirm"))
            .unwrap_or_default();
        let confirm_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));

        let depend_target = kind.depend_lookup();
        let supports_deps = connection
            .as_ref()
            .is_some_and(|c| c.capabilities().supports_dependencies_lookup);
        let dependents_loading = depend_target.is_some() && supports_deps;

        if supports_deps
            && let (Some(conn), Some((schema, obj))) = (connection, depend_target)
        {
            cx.spawn(async move |this, cx| {
                let res = runtime::run_on_tokio(async move {
                    conn.list_dependents(&schema, obj.as_deref()).await
                })
                .await;
                let _ = this.update(cx, |dlg, cx| {
                    dlg.dependents_loading = false;
                    if let Ok(deps) = res {
                        dlg.dependents = deps;
                    }
                    cx.notify();
                });
            })
            .detach();
        }

        Self {
            kind,
            dependents_loading,
            dependents: Vec::new(),
            confirm_input,
            on_confirm,
        }
    }
}

impl Render for DdlConfirmDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sql = self.kind.generate_sql();
        let sql_for_copy = sql.clone();
        let required_name = self.kind.required_confirm_name().map(str::to_string);
        let typed = self.confirm_input.read(cx).value().trim().to_string();
        let can_confirm = match &required_name {
            Some(expected) => typed == *expected,
            None => true,
        };

        let mut options_row = div().h_flex().gap_4().items_center();

        match self.kind {
            DestructiveDdlKind::DropDatabase { force, .. } => {
                options_row = options_row.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Switch::new("ddl-opt-force")
                                .checked(force)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    if let DestructiveDdlKind::DropDatabase { force, .. } =
                                        &mut this.kind
                                    {
                                        *force = *checked;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(Label::new("WITH (FORCE) — terminate active sessions").text_xs()),
                );
            }
            DestructiveDdlKind::DropSchema { cascade, .. }
            | DestructiveDdlKind::DropRelation { cascade, .. } => {
                options_row = options_row.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Switch::new("ddl-opt-cascade")
                                .checked(cascade)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    match &mut this.kind {
                                        DestructiveDdlKind::DropSchema { cascade, .. }
                                        | DestructiveDdlKind::DropRelation { cascade, .. } => {
                                            *cascade = *checked;
                                        }
                                        _ => {}
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Label::new("CASCADE (drop dependent objects automatically)")
                                .text_xs(),
                        ),
                );
            }
            DestructiveDdlKind::TruncateTable {
                restart_identity,
                cascade,
                ..
            }
            | DestructiveDdlKind::TruncateAllTables {
                restart_identity,
                cascade,
                ..
            } => {
                options_row = options_row
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("ddl-opt-restart-id")
                                    .checked(restart_identity)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        match &mut this.kind {
                                            DestructiveDdlKind::TruncateTable {
                                                restart_identity,
                                                ..
                                            }
                                            | DestructiveDdlKind::TruncateAllTables {
                                                restart_identity,
                                                ..
                                            } => {
                                                *restart_identity = *checked;
                                            }
                                            _ => {}
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(Label::new("RESTART IDENTITY").text_xs()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("ddl-opt-trunc-cascade")
                                    .checked(cascade)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        match &mut this.kind {
                                            DestructiveDdlKind::TruncateTable {
                                                cascade, ..
                                            }
                                            | DestructiveDdlKind::TruncateAllTables {
                                                cascade, ..
                                            } => {
                                                *cascade = *checked;
                                            }
                                            _ => {}
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(Label::new("CASCADE").text_xs()),
                    );
            }
        }

        div()
            .v_flex()
            .gap_3()
            .w_full()
            // Warning description
            .child(
                Label::new(self.kind.description())
                    .text_xs()
                    .text_color(theme.muted_foreground),
            )
            // Options (CASCADE / RESTART IDENTITY / FORCE)
            .child(options_row)
            // Dependents section (if applicable)
            .when(
                self.dependents_loading || !self.dependents.is_empty(),
                |el| {
                    el.child(
                        div()
                            .v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(6.))
                            .bg(theme.warning.opacity(0.10))
                            .border_1()
                            .border_color(theme.warning.opacity(0.45))
                            .child(
                                Label::new(if self.dependents_loading {
                                    "Checking dependent objects…".to_string()
                                } else {
                                    format!(
                                        "Dependent / contained objects ({}):",
                                        self.dependents.len()
                                    )
                                })
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.warning),
                            )
                            .when(!self.dependents.is_empty(), |box_el| {
                                box_el.child(
                                    div()
                                        .id("ddl-dependents-scroll")
                                        .v_flex()
                                        .max_h(px(90.))
                                        .overflow_y_scroll()
                                        .children(self.dependents.iter().map(|d| {
                                            Label::new(format!("• {d}"))
                                                .text_xs()
                                                .text_color(theme.foreground)
                                        })),
                                )
                            }),
                    )
                },
            )
            // Generated SQL Preview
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
                                Label::new("Generated SQL")
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                Button::new("ddl-copy-sql")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Copy)
                                    .label("Copy SQL")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            sql_for_copy.clone(),
                                        ));
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("ddl-confirm-sql-scroll")
                            .p_2p5()
                            .max_h(px(140.))
                            .overflow_y_scroll()
                            .rounded(px(6.))
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .child(sql.clone()),
                    ),
            )
            // Type-the-name confirmation input (for Drop Database / Schema / Table)
            .when_some(required_name, |el, expected| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            Label::new(format!("Type \"{expected}\" to confirm:"))
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.danger),
                        )
                        .child(Input::new(&self.confirm_input).small()),
                )
            })
            // Footer buttons
            .child(
                div()
                    .h_flex()
                    .pt_2()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("ddl-confirm-cancel")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("ddl-confirm-ok")
                            .danger()
                            .small()
                            .disabled(!can_confirm)
                            .icon(IconName::Trash)
                            .label("Execute")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let final_sql = this.kind.generate_sql();
                                let cb = this.on_confirm.clone();
                                cb(final_sql, window, cx);
                                window.close_dialog(cx);
                            })),
                    ),
            )
    }
}

/// Open the shared destructive-DDL confirmation modal.
pub fn open_ddl_confirm_dialog(
    connection: Option<Arc<dyn DbConnection>>,
    kind: DestructiveDdlKind,
    on_confirm: OnConfirmDdl,
    window: &mut Window,
    cx: &mut App,
) {
    let title = kind.title();
    let dlg = cx.new(|cx| DdlConfirmDialog::new(connection, kind, on_confirm, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(600.)).child(dlg.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::DestructiveDdlKind;

    #[::core::prelude::v1::test]
    fn generates_explicit_cascade_restrict_and_restart_identity_sql() {
        let drop_tbl = DestructiveDdlKind::DropRelation {
            schema: "public".into(),
            name: "users".into(),
            sql_kind: "TABLE".into(),
            cascade: false,
        };
        assert_eq!(drop_tbl.generate_sql(), "DROP TABLE \"public\".\"users\" RESTRICT;");
        assert_eq!(drop_tbl.required_confirm_name(), Some("users"));

        let trunc = DestructiveDdlKind::TruncateTable {
            schema: "public".into(),
            table: "logs".into(),
            restart_identity: true,
            cascade: true,
        };
        assert_eq!(
            trunc.generate_sql(),
            "TRUNCATE TABLE \"public\".\"logs\" RESTART IDENTITY CASCADE;"
        );
        assert_eq!(trunc.required_confirm_name(), None);

        let drop_db = DestructiveDdlKind::DropDatabase {
            database: "staging".into(),
            force: true,
        };
        assert_eq!(
            drop_db.generate_sql(),
            "DROP DATABASE \"staging\" WITH (FORCE);"
        );
        assert_eq!(drop_db.required_confirm_name(), Some("staging"));
    }
}
