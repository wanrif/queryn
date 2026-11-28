use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::*;
use queryn_core::{AppSettings, ThemePreference};
use crate::drivers::resolve_pg_tool;

const ROW_LIMIT_OPTIONS: [usize; 4] = [500, 1_000, 5_000, 10_000];

/// Events emitted by [`SettingsPageView`].
#[derive(Clone, Debug)]
pub enum SettingsPageEvent {
    Changed(AppSettings),
    CloseRequested,
}

impl EventEmitter<SettingsPageEvent> for SettingsPageView {}

/// Full Settings page for configuring Appearance (Light/Dark/System), SQL Editor,
/// and Query Execution preferences.
pub struct SettingsPageView {
    settings: AppSettings,
    pg_bin_input: Entity<InputState>,
}

impl SettingsPageView {
    pub fn new(settings: AppSettings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_bin = settings.pg_bin_dir.clone().unwrap_or_default();
        let pg_bin_input = cx.new(|cx| {
            let s = InputState::new(window, cx)
                .placeholder("Auto-detect (or e.g. C:\\Program Files\\PostgreSQL\\16\\bin)");
            if initial_bin.is_empty() {
                s
            } else {
                s.default_value(initial_bin)
            }
        });
        Self {
            settings,
            pg_bin_input,
        }
    }

    pub fn set_settings(
        &mut self,
        settings: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bin_val = settings.pg_bin_dir.clone().unwrap_or_default();
        self.pg_bin_input.update(cx, |inp, cx| {
            if inp.value().as_ref() != bin_val {
                inp.set_value(bin_val, window, cx);
            }
        });
        self.settings = settings;
        cx.notify();
    }

    fn update_and_emit(
        &mut self,
        f: impl FnOnce(&mut AppSettings),
        cx: &mut Context<Self>,
    ) {
        f(&mut self.settings);
        cx.emit(SettingsPageEvent::Changed(self.settings.clone()));
        cx.notify();
    }
}

impl Render for SettingsPageView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let current_theme = self.settings.theme;
        let current_limit = self.settings.default_row_limit;
        let line_numbers = self.settings.editor_line_numbers;
        let soft_wrap = self.settings.editor_soft_wrap;

        div()
            .v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            // Header bar
            .child(
                div()
                    .h_flex()
                    .h(px(44.))
                    .px_4()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.tab_bar)
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(IconName::Settings)
                                    .size_4()
                                    .text_color(theme.primary),
                            )
                            .child(Label::new("Settings").text_base().font_semibold()),
                    )
                    .child(
                        Button::new("settings-back")
                            .secondary()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .label("Back to Editor")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SettingsPageEvent::CloseRequested);
                            })),
                    ),
            )
            // Scrollable settings body
            .child(
                div()
                    .id("settings-scroll-body")
                    .v_flex()
                    .flex_1()
                    .overflow_y_scroll()
                    .p_6()
                    .gap_6()
                    .max_w(px(760.))
                    // 1. Appearance section
                    .child(section_card(
                        IconName::SunMoon,
                        "Appearance",
                        "Choose how Queryn looks on your desktop.",
                        div().v_flex().gap_3().child(setting_row(
                            "Theme Mode",
                            "Switch between System, Light, and Dark appearance.",
                            div()
                                .h_flex()
                                .gap_2()
                                .children(ThemePreference::ALL.into_iter().map(|pref| {
                                    let active = current_theme == pref;
                                    let btn = Button::new(format!("theme-{}", pref.label()))
                                        .small()
                                        .label(pref.label());
                                    let btn = if active { btn.primary() } else { btn.secondary() };
                                    btn.on_click(cx.listener(move |this, _, _, cx| {
                                        this.update_and_emit(|s| s.theme = pref, cx);
                                    }))
                                })),
                            cx,
                        )),
                        cx,
                    ))
                    // 2. SQL Editor section
                    .child(section_card(
                        IconName::Code,
                        "SQL Editor",
                        "Customize editing behavior for all SQL tabs.",
                        div()
                            .v_flex()
                            .gap_4()
                            .child(setting_row(
                                "Line Numbers",
                                "Display line numbers in the SQL editor gutter.",
                                Switch::new("setting-line-numbers")
                                    .checked(line_numbers)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        let v = *checked;
                                        this.update_and_emit(|s| s.editor_line_numbers = v, cx);
                                    })),
                                cx,
                            ))
                            .child(setting_row(
                                "Soft Wrap",
                                "Wrap long SQL lines to fit the editor width.",
                                Switch::new("setting-soft-wrap")
                                    .checked(soft_wrap)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        let v = *checked;
                                        this.update_and_emit(|s| s.editor_soft_wrap = v, cx);
                                    })),
                                cx,
                            )),
                        cx,
                    ))
                    // 3. Query Execution section
                    .child(section_card(
                        IconName::DatabaseZap,
                        "Query Execution",
                        "Control streaming row limits for the result grid.",
                        div().v_flex().gap_3().child(setting_row(
                            "Default Row Limit",
                            "Maximum rows fetched per query before pausing with 'Load More'.",
                            div()
                                .h_flex()
                                .gap_2()
                                .children(ROW_LIMIT_OPTIONS.into_iter().map(|limit| {
                                    let active = current_limit == limit;
                                    let btn = Button::new(format!("row-limit-{limit}"))
                                        .small()
                                        .label(limit.to_string());
                                    let btn = if active { btn.primary() } else { btn.secondary() };
                                    btn.on_click(cx.listener(move |this, _, _, cx| {
                                        this.update_and_emit(
                                            |s| s.default_row_limit = limit,
                                            cx,
                                        );
                                    }))
                                })),
                            cx,
                        )),
                        cx,
                    ))
                    // 4. PostgreSQL CLI Tools section
                    .child({
                        let detected = resolve_pg_tool("pg_dump", self.settings.pg_bin_dir.as_deref())
                            .map(|p| format!("Detected pg_dump: {}", p.display()))
                            .unwrap_or_else(|| {
                                "pg_dump not found automatically — specify a bin directory below."
                                    .to_string()
                            });
                        section_card(
                            IconName::Terminal,
                            "PostgreSQL CLI Tools",
                            "Optional directory containing pg_dump, pg_restore, and psql for Backup & Restore.",
                            div()
                                .v_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&self.pg_bin_input).small()),
                                        )
                                        .child(
                                            Button::new("save-pg-bin-dir")
                                                .primary()
                                                .small()
                                                .label("Save")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let raw = this
                                                        .pg_bin_input
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .to_string();
                                                    let opt = if raw.is_empty() {
                                                        None
                                                    } else {
                                                        Some(raw)
                                                    };
                                                    this.update_and_emit(
                                                        |s| s.pg_bin_dir = opt,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("clear-pg-bin-dir")
                                                .ghost()
                                                .small()
                                                .label("Reset")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.pg_bin_input.update(cx, |inp, cx| {
                                                        inp.set_value(String::new(), window, cx);
                                                    });
                                                    this.update_and_emit(
                                                        |s| s.pg_bin_dir = None,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                )
                                .child(
                                    Label::new(detected)
                                        .text_xs()
                                        .text_color(theme.muted_foreground),
                                ),
                            cx,
                        )
                    })
                    // 5. About section
                    .child(section_card(
                        IconName::Info,
                        "About Queryn",
                        "Desktop SQL editor & database manager for PostgreSQL, SQLite, and MySQL / MariaDB.",
                        div()
                            .v_flex()
                            .gap_1()
                            .child(
                                Label::new(format!("Version: {}", env!("CARGO_PKG_VERSION")))
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                Label::new("Stack: Rust · GPUI · gpui-component · tokio-postgres · rusqlite · mysql_async")
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                Label::new(
                                    "Passwords are stored securely in your OS keychain; preferences and history are saved in local SQLite.",
                                )
                                .text_xs()
                                .text_color(theme.muted_foreground),
                            ),
                        cx,
                    )),
            )
    }
}

fn section_card(
    icon: IconName,
    title: &'static str,
    subtitle: &'static str,
    body: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .v_flex()
        .gap_3()
        .p_4()
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.35))
        .child(
            div()
                .h_flex()
                .gap_2p5()
                .items_center()
                .child(Icon::new(icon).size_4().text_color(theme.primary))
                .child(
                    div()
                        .v_flex()
                        .gap_0p5()
                        .child(Label::new(title).text_sm().font_semibold())
                        .child(
                            Label::new(subtitle)
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        ),
                ),
        )
        .child(div().h(px(1.)).w_full().bg(theme.border))
        .child(body)
}

fn setting_row(
    title: &'static str,
    description: &'static str,
    control: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .v_flex()
                .gap_0p5()
                .child(Label::new(title).text_sm().font_medium())
                .child(
                    Label::new(description)
                        .text_xs()
                        .text_color(theme.muted_foreground),
                ),
        )
        .child(control)
}
