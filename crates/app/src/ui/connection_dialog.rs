use std::rc::Rc;

use chrono::Utc;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Disableable as _, Sizable as _, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{
    ConnectionConfig, ConnectionEnvironment, DriverKind, SecretPassword, SshTunnelConfig, SslMode,
    parse_connection_string, parse_mysql_connection_string,
};
use uuid::Uuid;

use crate::runtime;

#[derive(Clone, Debug)]
enum TestStatus {
    Idle,
    Testing,
    Success(String),
    Error(String),
}

pub type OnSaveCallback = Rc<dyn Fn(ConnectionConfig, Option<SecretPassword>, &mut Window, &mut App)>;

/// Persistent form state for the Add / Edit PostgreSQL Connection modal dialog.
pub struct ConnectionFormState {
    editing_id: Option<Uuid>,
    created_at: chrono::DateTime<Utc>,
    driver: DriverKind,
    conn_string_input: Entity<InputState>,
    name_input: Entity<InputState>,
    sqlite_path_input: Entity<InputState>,
    sqlite_create_if_missing: bool,
    host_input: Entity<InputState>,
    port_input: Entity<InputState>,
    database_input: Entity<InputState>,
    user_input: Entity<InputState>,
    password_input: Entity<InputState>,
    ssl_mode: SslMode,
    show_ssl_certs: bool,
    ssl_root_cert_input: Entity<InputState>,
    ssl_client_cert_input: Entity<InputState>,
    ssl_client_key_input: Entity<InputState>,
    ssh_enabled: bool,
    ssh_host_input: Entity<InputState>,
    ssh_port_input: Entity<InputState>,
    ssh_user_input: Entity<InputState>,
    ssh_key_input: Entity<InputState>,
    read_only: bool,
    environment: ConnectionEnvironment,
    password_dirty: bool,
    test_status: TestStatus,
    validation_error: Option<String>,
    on_save: OnSaveCallback,
}

impl ConnectionFormState {
    pub fn new(
        existing: Option<&ConnectionConfig>,
        existing_password: Option<SecretPassword>,
        on_save: OnSaveCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let conn_string_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("postgres://user:pass@localhost:5432/db or mysql://user:pass@localhost:3306/db")
        });
        let name_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("My Database");
            if let Some(cfg) = existing {
                s.default_value(cfg.name.clone())
            } else {
                s
            }
        });
        let host_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("localhost")
                .default_value(
                    existing
                        .map(|c| c.host.clone())
                        .unwrap_or_else(|| "localhost".into()),
                )
        });
        let port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("5432")
                .default_value(
                    existing
                        .map(|c| c.port.to_string())
                        .unwrap_or_else(|| "5432".into()),
                )
        });
        let database_input = cx.new(|cx| {
            let s = InputState::new(window, cx)
                .placeholder("Optional (leave blank to browse all databases)");
            if let Some(cfg) = existing {
                if !cfg.database.is_empty() {
                    s.default_value(cfg.database.clone())
                } else {
                    s
                }
            } else {
                s
            }
        });
        let user_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("username")
                .default_value(
                    existing
                        .map(|c| c.username.clone())
                        .unwrap_or_else(|| "postgres".into()),
                )
        });
        let password_input = cx.new(|cx| {
            let s = InputState::new(window, cx)
                .placeholder("Password (stored in OS keychain)")
                .masked(true);
            if let Some(pw) = existing_password {
                s.default_value(pw.expose().to_string())
            } else {
                s
            }
        });

        let ssl_root_cert_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("/path/to/root-ca.pem (optional)");
            if let Some(p) = existing.and_then(|c| c.ssl_root_cert.clone()) {
                s.default_value(p)
            } else {
                s
            }
        });
        let ssl_client_cert_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("/path/to/client-cert.pem (optional)");
            if let Some(p) = existing.and_then(|c| c.ssl_client_cert.clone()) {
                s.default_value(p)
            } else {
                s
            }
        });
        let ssl_client_key_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("/path/to/client-key.pem (optional)");
            if let Some(p) = existing.and_then(|c| c.ssl_client_key.clone()) {
                s.default_value(p)
            } else {
                s
            }
        });

        let ssh_existing = existing.and_then(|c| c.ssh_tunnel.as_ref());
        let ssh_enabled = ssh_existing.is_some_and(|s| s.enabled);
        let ssh_host_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("bastion.example.com");
            if let Some(h) = ssh_existing.map(|s| s.host.clone()).filter(|h| !h.is_empty()) {
                s.default_value(h)
            } else {
                s
            }
        });
        let ssh_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("22")
                .default_value(
                    ssh_existing
                        .map(|s| s.port.to_string())
                        .unwrap_or_else(|| "22".into()),
                )
        });
        let ssh_user_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("ubuntu");
            if let Some(u) = ssh_existing
                .map(|s| s.username.clone())
                .filter(|u| !u.is_empty())
            {
                s.default_value(u)
            } else {
                s
            }
        });
        let ssh_key_input = cx.new(|cx| {
            let s = InputState::new(window, cx).placeholder("~/.ssh/id_ed25519 (optional)");
            if let Some(k) = ssh_existing.and_then(|s| s.private_key_path.clone()) {
                s.default_value(k)
            } else {
                s
            }
        });

        let has_custom_certs = existing.is_some_and(|c| {
            c.ssl_root_cert.is_some()
                || c.ssl_client_cert.is_some()
                || c.ssl_client_key.is_some()
        });

        let driver = existing.map(|c| c.driver).unwrap_or(DriverKind::Postgres);
        let sqlite_path_input = cx.new(|cx| {
            let s = InputState::new(window, cx)
                .placeholder("/path/to/database.db (or :memory:)");
            if let Some(p) = existing.and_then(|c| c.sqlite_path.clone()) {
                s.default_value(p)
            } else {
                s
            }
        });
        let sqlite_create_if_missing =
            existing.is_none_or(|c| c.sqlite_create_if_missing);

        Self {
            editing_id: existing.map(|c| c.id),
            created_at: existing.map(|c| c.created_at).unwrap_or_else(Utc::now),
            driver,
            conn_string_input,
            name_input,
            sqlite_path_input,
            sqlite_create_if_missing,
            host_input,
            port_input,
            database_input,
            user_input,
            password_input,
            ssl_mode: existing.map(|c| c.ssl_mode).unwrap_or(SslMode::Prefer),
            show_ssl_certs: has_custom_certs,
            ssl_root_cert_input,
            ssl_client_cert_input,
            ssl_client_key_input,
            ssh_enabled,
            ssh_host_input,
            ssh_port_input,
            ssh_user_input,
            ssh_key_input,
            read_only: existing.is_some_and(|c| c.read_only),
            environment: existing
                .map(|c| c.environment)
                .unwrap_or(ConnectionEnvironment::None),
            password_dirty: existing.is_none(),
            test_status: TestStatus::Idle,
            validation_error: None,
            on_save,
        }
    }

    fn parse_url_into_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.conn_string_input.read(cx).value().to_string();
        let parsed = if raw.trim().starts_with("mysql://") || raw.trim().starts_with("mariadb://") {
            self.driver = DriverKind::MySql;
            parse_mysql_connection_string(&raw)
        } else {
            parse_connection_string(&raw)
        };
        match parsed {
            Ok((cfg, pw)) => {
                self.validation_error = None;
                if self.name_input.read(cx).value().trim().is_empty() {
                    self.name_input
                        .update(cx, |s, cx| s.set_value(cfg.name, window, cx));
                }
                self.host_input
                    .update(cx, |s, cx| s.set_value(cfg.host, window, cx));
                self.port_input
                    .update(cx, |s, cx| s.set_value(cfg.port.to_string(), window, cx));
                self.database_input
                    .update(cx, |s, cx| s.set_value(cfg.database, window, cx));
                self.user_input
                    .update(cx, |s, cx| s.set_value(cfg.username, window, cx));
                if let Some(password) = pw {
                    self.password_input.update(cx, |s, cx| {
                        s.set_value(password.expose().to_string(), window, cx)
                    });
                    self.password_dirty = true;
                }
                self.ssl_mode = cfg.ssl_mode;
                cx.notify();
            }
            Err(err) => {
                self.validation_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    fn browse_sqlite_existing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select SQLite Database File".into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path_str = path.to_string_lossy().to_string();
            let file_stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("SQLite")
                .to_string();
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |form, cx| {
                    form.sqlite_path_input
                        .update(cx, |s, cx| s.set_value(path_str, window, cx));
                    if form.name_input.read(cx).value().trim().is_empty() {
                        form.name_input
                            .update(cx, |s, cx| s.set_value(file_stem, window, cx));
                    }
                    form.sqlite_create_if_missing = false;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn browse_sqlite_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = crate::platform::default_user_dir();
        let rx = cx.prompt_for_new_path(&dir, Some("database.db"));
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let path_str = path.to_string_lossy().to_string();
            let file_stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("SQLite")
                .to_string();
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |form, cx| {
                    form.sqlite_path_input
                        .update(cx, |s, cx| s.set_value(path_str, window, cx));
                    if form.name_input.read(cx).value().trim().is_empty() {
                        form.name_input
                            .update(cx, |s, cx| s.set_value(file_stem, window, cx));
                    }
                    form.sqlite_create_if_missing = true;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn build_config(&self, cx: &App) -> Result<(ConnectionConfig, Option<SecretPassword>), String> {
        let name = self.name_input.read(cx).value().trim().to_string();

        if self.driver == DriverKind::Sqlite {
            let path = self.sqlite_path_input.read(cx).value().trim().to_string();
            let mut cfg = ConnectionConfig::new_sqlite(
                name,
                path,
                self.read_only,
                self.sqlite_create_if_missing,
            );
            if let Some(id) = self.editing_id {
                cfg.id = id;
            }
            cfg.environment = self.environment;
            cfg.created_at = self.created_at;
            cfg.updated_at = Utc::now();
            cfg.validate().map_err(|e| e.to_string())?;
            return Ok((cfg, None));
        }

        let host = self.host_input.read(cx).value().trim().to_string();
        let port_str = self.port_input.read(cx).value().trim().to_string();
        let port: u16 = port_str
            .parse()
            .map_err(|_| "Port must be a valid number between 1 and 65535".to_string())?;
        let database = self.database_input.read(cx).value().trim().to_string();
        let username = self.user_input.read(cx).value().trim().to_string();
        let pw_str = self.password_input.read(cx).value().to_string();

        let opt_input = |input: &Entity<InputState>| -> Option<String> {
            let v = input.read(cx).value().trim().to_string();
            if v.is_empty() { None } else { Some(v) }
        };

        let ssh_tunnel = if self.ssh_enabled {
            let ssh_host = self.ssh_host_input.read(cx).value().trim().to_string();
            let ssh_port_str = self.ssh_port_input.read(cx).value().trim().to_string();
            let ssh_port: u16 = ssh_port_str
                .parse()
                .map_err(|_| "SSH port must be a valid number between 1 and 65535".to_string())?;
            let ssh_user = self.ssh_user_input.read(cx).value().trim().to_string();
            if ssh_host.is_empty() || ssh_user.is_empty() {
                return Err("SSH host and username are required when SSH tunnel is enabled".into());
            }
            Some(SshTunnelConfig {
                enabled: true,
                host: ssh_host,
                port: ssh_port,
                username: ssh_user,
                private_key_path: opt_input(&self.ssh_key_input),
            })
        } else {
            None
        };

        let cfg = ConnectionConfig {
            id: self.editing_id.unwrap_or_else(Uuid::new_v4),
            driver: self.driver,
            name,
            host,
            port,
            database,
            username,
            ssl_mode: self.ssl_mode,
            read_only: self.read_only,
            environment: self.environment,
            ssl_root_cert: opt_input(&self.ssl_root_cert_input),
            ssl_client_cert: opt_input(&self.ssl_client_cert_input),
            ssl_client_key: opt_input(&self.ssl_client_key_input),
            ssh_tunnel,
            sqlite_path: None,
            sqlite_create_if_missing: false,
            created_at: self.created_at,
            updated_at: Utc::now(),
        };
        cfg.validate().map_err(|e| e.to_string())?;

        let password = if pw_str.is_empty() {
            if self.password_dirty {
                Some(SecretPassword::new(""))
            } else {
                None
            }
        } else {
            Some(SecretPassword::new(pw_str))
        };

        Ok((cfg, password))
    }

    fn run_test_connection(&mut self, cx: &mut Context<Self>) {
        let (cfg, password) = match self.build_config(cx) {
            Ok(v) => v,
            Err(err) => {
                self.validation_error = Some(err);
                cx.notify();
                return;
            }
        };

        self.validation_error = None;
        self.test_status = TestStatus::Testing;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = runtime::run_on_tokio(async move {
                crate::drivers::test_connection(&cfg, password.as_ref()).await
            })
            .await;

            let _ = this.update(cx, |state, cx| {
                state.test_status = match result {
                    Ok(version) => TestStatus::Success(version),
                    Err(err) => TestStatus::Error(err.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.build_config(cx) {
            Ok((cfg, password)) => {
                self.validation_error = None;
                let cb = self.on_save.clone();
                cb(cfg, password, window, cx);
                window.close_dialog(cx);
            }
            Err(err) => {
                self.validation_error = Some(err);
                cx.notify();
            }
        }
    }
}

impl Render for ConnectionFormState {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_testing = matches!(self.test_status, TestStatus::Testing);
        let is_sqlite = self.driver == DriverKind::Sqlite;

        div()
            .v_flex()
            .gap_3()
            .w_full()
            // Driver selector
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        Label::new("Database Engine")
                            .text_xs()
                            .font_medium()
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().h_flex().gap_2().children(
                        DriverKind::ALL.into_iter().map(|drv| {
                            let active = self.driver == drv;
                            let btn = Button::new(format!("drv-{}", drv.as_str()))
                                .small()
                                .label(drv.display_name());
                            let btn = if active { btn.primary() } else { btn.secondary() };
                            btn.on_click(cx.listener(move |this, _, window, cx| {
                                let prev = this.driver;
                                this.driver = drv;
                                if prev != drv {
                                    if let Some(port) = drv.default_port() {
                                        this.port_input.update(cx, |s, cx| {
                                            s.set_value(port.to_string(), window, cx)
                                        });
                                    }
                                    if drv == DriverKind::MySql
                                        && this.user_input.read(cx).value().trim() == "postgres"
                                    {
                                        this.user_input
                                            .update(cx, |s, cx| s.set_value("root", window, cx));
                                    } else if drv == DriverKind::Postgres
                                        && this.user_input.read(cx).value().trim() == "root"
                                    {
                                        this.user_input.update(cx, |s, cx| {
                                            s.set_value("postgres", window, cx)
                                        });
                                    }
                                }
                                this.validation_error = None;
                                this.test_status = TestStatus::Idle;
                                cx.notify();
                            }))
                        }),
                    )),
            )
            // Connection string quick-import (network drivers)
            .when(!is_sqlite, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            Label::new("Connection URL (optional)")
                                .text_xs()
                                .font_medium()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div().flex_1().child(Input::new(&self.conn_string_input).small()),
                                )
                                .child(
                                    Button::new("parse-url")
                                        .secondary()
                                        .small()
                                        .label("Parse")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.parse_url_into_fields(window, cx);
                                        })),
                                ),
                        ),
                )
            })
            // Connection Name
            .child(field_row("Connection Name", Input::new(&self.name_input).small(), cx))
            // SQLite file path + Open/Create file pickers
            .when(is_sqlite, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            Label::new("SQLite Database File")
                                .text_xs()
                                .font_medium()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.sqlite_path_input).small()),
                                )
                                .child(
                                    Button::new("sqlite-open-file")
                                        .secondary()
                                        .small()
                                        .label("Open…")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.browse_sqlite_existing(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("sqlite-new-file")
                                        .secondary()
                                        .small()
                                        .label("New…")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.browse_sqlite_new(window, cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .py_1()
                        .child(
                            div()
                                .v_flex()
                                .child(Label::new("Create File If Missing").text_xs().font_medium())
                                .child(
                                    Label::new("Create a new SQLite database file when the path does not exist.")
                                        .text_xs()
                                        .text_color(theme.muted_foreground),
                                ),
                        )
                        .child(
                            Switch::new("sqlite-create-missing")
                                .checked(self.sqlite_create_if_missing)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.sqlite_create_if_missing = *checked;
                                    cx.notify();
                                })),
                        ),
                )
            })
            // Network driver fields (Host, Port, Database, User, Password, SSL, SSH)
            .when(!is_sqlite, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_3()
                        .child(
                            div()
                                .h_flex()
                                .gap_2()
                                .child(div().flex_1().child(field_row(
                                    "Host",
                                    Input::new(&self.host_input).small(),
                                    cx,
                                )))
                                .child(div().w(px(110.)).child(field_row(
                                    "Port",
                                    Input::new(&self.port_input).small(),
                                    cx,
                                ))),
                        )
                        .child(
                            div()
                                .h_flex()
                                .gap_2()
                                .child(div().flex_1().child(field_row(
                                    "Default Database (optional)",
                                    Input::new(&self.database_input).small(),
                                    cx,
                                )))
                                .child(div().flex_1().child(field_row(
                                    "Username",
                                    Input::new(&self.user_input).small(),
                                    cx,
                                ))),
                        )
                        .child(field_row(
                            "Password",
                            Input::new(&self.password_input).small(),
                            cx,
                        )),
                )
            })
            // SSL Mode
            .when(!is_sqlite, |el| {
                el.child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Label::new("SSL Mode")
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.muted_foreground),
                            )
                            .when(self.ssl_mode != SslMode::Disable, |el| {
                                el.child(
                                    Button::new("toggle-ssl-certs")
                                        .ghost()
                                        .xsmall()
                                        .label(if self.show_ssl_certs {
                                            "Hide Custom Certs"
                                        } else {
                                            "Custom CA / Client Certs…"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_ssl_certs = !this.show_ssl_certs;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(div().h_flex().gap_2().children(SslMode::ALL.into_iter().map(|mode| {
                        let active = self.ssl_mode == mode;
                        let btn = Button::new(format!("ssl-{}", mode.as_str()))
                            .small()
                            .label(mode.as_str());
                        let btn = if active { btn.primary() } else { btn.secondary() };
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            this.ssl_mode = mode;
                            cx.notify();
                        }))
                    })))
                    .when(self.show_ssl_certs && self.ssl_mode != SslMode::Disable, |el| {
                        el.child(
                            div()
                                .v_flex()
                                .gap_2()
                                .mt_1()
                                .p_2()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.secondary.opacity(0.3))
                                .child(field_row(
                                    "Root CA Certificate (PEM path)",
                                    Input::new(&self.ssl_root_cert_input).small(),
                                    cx,
                                ))
                                .child(
                                    div()
                                        .h_flex()
                                        .gap_2()
                                        .child(div().flex_1().child(field_row(
                                            "Client Cert (PEM path)",
                                            Input::new(&self.ssl_client_cert_input).small(),
                                            cx,
                                        )))
                                        .child(div().flex_1().child(field_row(
                                            "Client Key (PEM path)",
                                            Input::new(&self.ssl_client_key_input).small(),
                                            cx,
                                        ))),
                                ),
                        )
                    }),
                )
            })
            // SSH Tunnel
            .when(!is_sqlite, |el| {
                el.child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .py_1()
                            .child(
                                div()
                                    .v_flex()
                                    .child(Label::new("SSH Tunnel").text_xs().font_medium())
                                    .child(
                                        Label::new("Forward database port through an SSH bastion host (uses system ssh).")
                                            .text_xs()
                                            .text_color(theme.muted_foreground),
                                    ),
                            )
                            .child(
                                Switch::new("conn-ssh-tunnel")
                                    .checked(self.ssh_enabled)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.ssh_enabled = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(self.ssh_enabled, |el| {
                        el.child(
                            div()
                                .v_flex()
                                .gap_2()
                                .p_2()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.secondary.opacity(0.3))
                                .child(
                                    div()
                                        .h_flex()
                                        .gap_2()
                                        .child(div().flex_1().child(field_row(
                                            "SSH Host",
                                            Input::new(&self.ssh_host_input).small(),
                                            cx,
                                        )))
                                        .child(div().w(px(90.)).child(field_row(
                                            "SSH Port",
                                            Input::new(&self.ssh_port_input).small(),
                                            cx,
                                        ))),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .gap_2()
                                        .child(div().flex_1().child(field_row(
                                            "SSH Username",
                                            Input::new(&self.ssh_user_input).small(),
                                            cx,
                                        )))
                                        .child(div().flex_1().child(field_row(
                                            "Identity Key Path (optional)",
                                            Input::new(&self.ssh_key_input).small(),
                                            cx,
                                        ))),
                                ),
                        )
                    }),
                )
            })
            // Environment Badge
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        Label::new("Environment Badge")
                            .text_xs()
                            .font_medium()
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().h_flex().gap_2().children(
                        ConnectionEnvironment::ALL.into_iter().map(|env| {
                            let active = self.environment == env;
                            let btn = Button::new(format!("env-{}", env.as_str()))
                                .small()
                                .label(env.label());
                            let btn = if active {
                                if env == ConnectionEnvironment::Production {
                                    btn.danger()
                                } else {
                                    btn.primary()
                                }
                            } else {
                                btn.secondary()
                            };
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.environment = env;
                                cx.notify();
                            }))
                        }),
                    )),
            )
            // Read-Only Mode toggle
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .py_1()
                    .child(
                        div()
                            .v_flex()
                            .child(Label::new("Read-Only Mode").text_xs().font_medium())
                            .child(
                                Label::new("Block inline edits, DDL, and mutating SQL statements.")
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        Switch::new("conn-read-only")
                            .checked(self.read_only)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.read_only = *checked;
                                cx.notify();
                            })),
                    ),
            )
            // Validation error
            .when_some(self.validation_error.clone(), |el, err| {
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
            // Test status feedback
            .when_some(
                match &self.test_status {
                    TestStatus::Idle => None,
                    TestStatus::Testing => Some(("Testing connection…".to_string(), false, true)),
                    TestStatus::Success(v) => Some((format!("Connected: {v}"), true, false)),
                    TestStatus::Error(e) => Some((e.clone(), false, false)),
                },
                |el, (msg, ok, pending)| {
                    let color = if pending {
                        theme.muted_foreground
                    } else if ok {
                        theme.success
                    } else {
                        theme.danger
                    };
                    el.child(
                        div()
                            .p_2()
                            .rounded(px(6.))
                            .bg(color.opacity(0.12))
                            .border_1()
                            .border_color(color)
                            .child(Label::new(msg).text_xs().text_color(color)),
                    )
                },
            )
            // Actions row
            .child(
                div()
                    .h_flex()
                    .pt_2()
                    .items_center()
                    .justify_between()
                    .child(
                        Button::new("test-conn")
                            .secondary()
                            .small()
                            .disabled(is_testing)
                            .label(if is_testing {
                                "Testing…"
                            } else {
                                "Test Connection"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_test_connection(cx);
                            })),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                Button::new("cancel-conn")
                                    .ghost()
                                    .small()
                                    .label("Cancel")
                                    .on_click(|_, window, cx| {
                                        window.close_dialog(cx);
                                    }),
                            )
                            .child(
                                Button::new("save-conn")
                                    .primary()
                                    .small()
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

fn field_row(label: &'static str, input: impl IntoElement, cx: &App) -> impl IntoElement {
    div()
        .v_flex()
        .gap_1()
        .child(
            Label::new(label)
                .text_xs()
                .font_medium()
                .text_color(cx.theme().muted_foreground),
        )
        .child(input)
}

/// Open the Add or Edit Connection modal dialog.
pub fn open_connection_dialog(
    existing: Option<ConnectionConfig>,
    existing_password: Option<SecretPassword>,
    on_save: OnSaveCallback,
    window: &mut Window,
    cx: &mut App,
) {
    let title = if existing.is_some() {
        "Edit Database Connection"
    } else {
        "New Database Connection"
    };

    let form = cx.new(|cx| {
        ConnectionFormState::new(existing.as_ref(), existing_password, on_save, window, cx)
    });

    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title)
            .w(px(520.))
            .child(form.clone())
    });
}
