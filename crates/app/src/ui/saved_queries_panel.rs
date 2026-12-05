use std::collections::BTreeMap;
use std::rc::Rc;

use chrono::Utc;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::SavedQuery;
use uuid::Uuid;

/// Events emitted by [`SavedQueriesPanelView`].
#[derive(Clone, Debug)]
pub enum SavedQueriesPanelEvent {
    LoadQuery { name: String, sql: String },
    DeleteRequested(Uuid),
    CloseRequested,
}

impl EventEmitter<SavedQueriesPanelEvent> for SavedQueriesPanelView {}

/// Side panel displaying saved SQL queries grouped by folder with instant search.
pub struct SavedQueriesPanelView {
    queries: Vec<SavedQuery>,
    search_input: Entity<InputState>,
    _search_sub: Subscription,
}

impl SavedQueriesPanelView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter saved queries…"));
        let search_sub = cx.subscribe(&search_input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });

        Self {
            queries: Vec::new(),
            search_input,
            _search_sub: search_sub,
        }
    }

    pub fn set_queries(&mut self, queries: Vec<SavedQuery>, cx: &mut Context<Self>) {
        self.queries = queries;
        cx.notify();
    }
}

impl Render for SavedQueriesPanelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let filter = self.search_input.read(cx).value().trim().to_lowercase();

        let mut grouped: BTreeMap<String, Vec<&SavedQuery>> = BTreeMap::new();
        for q in &self.queries {
            if !filter.is_empty()
                && !q.name.to_lowercase().contains(&filter)
                && !q.folder.to_lowercase().contains(&filter)
                && !q.sql.to_lowercase().contains(&filter)
            {
                continue;
            }
            let folder = if q.folder.trim().is_empty() {
                "General".to_string()
            } else {
                q.folder.clone()
            };
            grouped.entry(folder).or_default().push(q);
        }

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
                                Icon::new(IconName::Bookmark)
                                    .size_3p5()
                                    .text_color(theme.primary),
                            )
                            .child(Label::new("Saved Queries").text_sm().font_semibold()),
                    )
                    .child(
                        Button::new("close-saved-queries")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SavedQueriesPanelEvent::CloseRequested);
                            })),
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
                    .id("saved-queries-scroll-list")
                    .v_flex()
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .gap_3()
                    .when(grouped.is_empty(), |el| {
                        el.p_3().child(
                            Label::new(if self.queries.is_empty() {
                                "No saved queries yet. Use 'Save' in the SQL editor toolbar."
                            } else {
                                "No saved queries match your filter."
                            })
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        )
                    })
                    .children(grouped.into_iter().map(|(folder, items)| {
                        div()
                            .v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .gap_1()
                                    .items_center()
                                    .px_1()
                                    .child(
                                        Icon::new(IconName::Folder)
                                            .size_3()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        Label::new(format!("{folder} ({})", items.len()))
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(theme.muted_foreground),
                                    ),
                            )
                            .children(items.into_iter().map(|q| {
                                let id = q.id;
                                let name_click = q.name.clone();
                                let sql_click = q.sql.clone();
                                let preview = q
                                    .sql
                                    .lines()
                                    .map(str::trim)
                                    .filter(|l| !l.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                let preview = if preview.len() > 110 {
                                    format!("{}…", &preview[..preview.floor_char_boundary(110)])
                                } else {
                                    preview
                                };

                                div()
                                    .id(SharedString::from(format!("saved-q-{id}")))
                                    .v_flex()
                                    .gap_0p5()
                                    .p_2()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .cursor_pointer()
                                    .hover(|el| el.bg(theme.list_hover))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(SavedQueriesPanelEvent::LoadQuery {
                                            name: name_click.clone(),
                                            sql: sql_click.clone(),
                                        });
                                    }))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_1()
                                            .child(
                                                Label::new(q.name.clone()).text_xs().font_medium(),
                                            )
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "del-saved-q-{id}"
                                                )))
                                                .ghost()
                                                .xsmall()
                                                .icon(IconName::Trash)
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(
                                                        SavedQueriesPanelEvent::DeleteRequested(id),
                                                    );
                                                })),
                                            ),
                                    )
                                    .child(
                                        Label::new(preview)
                                            .text_xs()
                                            .text_color(theme.muted_foreground),
                                    )
                            }))
                    })),
            )
    }
}

pub type OnSaveQueryCallback = Rc<dyn Fn(SavedQuery, &mut Window, &mut App)>;

struct SaveQueryForm {
    name_input: Entity<InputState>,
    folder_input: Entity<InputState>,
    sql: String,
    error: Option<String>,
    on_save: OnSaveQueryCallback,
}

impl SaveQueryForm {
    fn new(
        default_name: String,
        sql: String,
        on_save: OnSaveQueryCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Active users report")
                .default_value(default_name)
        });
        let folder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("General")
                .default_value("General")
        });
        Self {
            name_input,
            folder_input,
            sql,
            error: None,
            on_save,
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Query name cannot be empty.".into());
            cx.notify();
            return;
        }
        let folder = self.folder_input.read(cx).value().trim().to_string();
        let folder = if folder.is_empty() {
            "General".to_string()
        } else {
            folder
        };
        let now = Utc::now();
        let saved = SavedQuery {
            id: Uuid::new_v4(),
            folder,
            name,
            sql: self.sql.clone(),
            created_at: now,
            updated_at: now,
        };
        let cb = self.on_save.clone();
        cb(saved, window, cx);
        window.close_dialog(cx);
    }
}

impl Render for SaveQueryForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .v_flex()
            .gap_3()
            .w_full()
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        Label::new("Query Name")
                            .text_xs()
                            .font_medium()
                            .text_color(theme.muted_foreground),
                    )
                    .child(Input::new(&self.name_input).small()),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        Label::new("Folder")
                            .text_xs()
                            .font_medium()
                            .text_color(theme.muted_foreground),
                    )
                    .child(Input::new(&self.folder_input).small()),
            )
            .when_some(self.error.clone(), |el, err| {
                el.child(Label::new(err).text_xs().text_color(theme.danger))
            })
            .child(
                div()
                    .h_flex()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("cancel-save-query")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm-save-query")
                            .primary()
                            .small()
                            .label("Save Query")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit(window, cx);
                            })),
                    ),
            )
    }
}

/// Open a modal dialog to save the current SQL into a named folder.
pub fn open_save_query_dialog(
    default_name: String,
    sql: String,
    on_save: OnSaveQueryCallback,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| SaveQueryForm::new(default_name, sql, on_save, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title("Save Query").w(px(420.)).child(form.clone())
    });
}
