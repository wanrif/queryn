use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::QueryHistoryEntry;

/// Events emitted by [`HistoryPanelView`].
#[derive(Clone, Debug)]
pub enum HistoryPanelEvent {
    LoadSql(String),
    ClearRequested,
    CloseRequested,
}

impl EventEmitter<HistoryPanelEvent> for HistoryPanelView {}

/// Side panel displaying persisted query execution history with search filter.
pub struct HistoryPanelView {
    entries: Vec<QueryHistoryEntry>,
    search_input: Entity<InputState>,
    _search_sub: Subscription,
}

impl HistoryPanelView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter history…"));
        let search_sub = cx.subscribe(&search_input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            entries: Vec::new(),
            search_input,
            _search_sub: search_sub,
        }
    }

    pub fn set_entries(&mut self, entries: Vec<QueryHistoryEntry>, cx: &mut Context<Self>) {
        self.entries = entries;
        cx.notify();
    }
}

impl Render for HistoryPanelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let filter = self.search_input.read(cx).value().trim().to_lowercase();
        let filtered_entries: Vec<&QueryHistoryEntry> = self
            .entries
            .iter()
            .filter(|e| {
                filter.is_empty()
                    || e.sql.to_lowercase().contains(&filter)
                    || e.connection_name.to_lowercase().contains(&filter)
            })
            .collect();

        div()
            .v_flex()
            .size_full()
            .bg(theme.sidebar)
            .border_l_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .h(px(38.))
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
                                Icon::new(IconName::Clock)
                                    .size_3p5()
                                    .text_color(theme.primary),
                            )
                            .child(Label::new("Query History").text_sm().font_semibold()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_1()
                            .when(!self.entries.is_empty(), |el| {
                                el.child(
                                    Button::new("clear-history")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Trash)
                                        .label("Clear")
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(HistoryPanelEvent::ClearRequested);
                                        })),
                                )
                            })
                            .child(
                                Button::new("close-history")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(HistoryPanelEvent::CloseRequested);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Input::new(&self.search_input).small()),
            )
            .child(
                div()
                    .id("history-scroll-list")
                    .v_flex()
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .gap_2()
                    .when(filtered_entries.is_empty(), |el| {
                        el.p_3().child(
                            Label::new(if self.entries.is_empty() {
                                "No queries recorded yet."
                            } else {
                                "No history entries match your filter."
                            })
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        )
                    })
                    .children(filtered_entries.into_iter().map(|entry| {
                        let sql_full = entry.sql.clone();
                        let preview = entry
                            .sql
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let preview = if preview.len() > 140 {
                            format!("{}…", &preview[..preview.floor_char_boundary(140)])
                        } else {
                            preview
                        };
                        let is_ok = entry.status == "ok";
                        let time_str = entry.executed_at.format("%H:%M:%S").to_string();
                        let meta = format!(
                            "{} · {} · {} ms",
                            entry.connection_name, time_str, entry.duration_ms
                        );

                        div()
                            .id(SharedString::from(format!("hist-{}", entry.id)))
                            .v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(theme.border)
                            .cursor_pointer()
                            .hover(|el| el.bg(theme.list_hover))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(HistoryPanelEvent::LoadSql(sql_full.clone()));
                            }))
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        Label::new(meta)
                                            .text_xs()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        Icon::new(if is_ok {
                                            IconName::CircleCheck
                                        } else {
                                            IconName::CircleX
                                        })
                                        .size_3p5()
                                        .flex_none()
                                        .text_color(if is_ok {
                                            theme.success
                                        } else {
                                            theme.danger
                                        }),
                                    ),
                            )
                            .child(Label::new(preview).text_xs())
                    })),
            )
    }
}
