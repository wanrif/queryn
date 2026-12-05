//! Quick Search (`Ctrl+K` / `Ctrl+P`) command-palette modal to jump to any table, view, or
//! materialized view across connected databases.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{DbConnection, ObjectKind};
use uuid::Uuid;

/// A searchable relation entry shown in Quick Search.
#[derive(Clone)]
pub struct QuickSearchEntry {
    pub connection_id: Uuid,
    pub connection_name: String,
    pub database: String,
    pub connection: Arc<dyn DbConnection>,
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
    pub estimated_rows: Option<i64>,
    pub is_active_context: bool,
}

impl QuickSearchEntry {
    fn key(&self) -> (Uuid, &str, &str, &str) {
        (
            self.connection_id,
            self.database.as_str(),
            self.schema.as_str(),
            self.name.as_str(),
        )
    }

    fn kind_badge(&self) -> &'static str {
        match self.kind {
            ObjectKind::Table => "table",
            ObjectKind::View => "view",
            ObjectKind::MaterializedView => "mview",
            ObjectKind::Function => "fn",
        }
    }

    fn kind_icon(&self) -> IconName {
        match self.kind {
            ObjectKind::Table => IconName::Table2,
            ObjectKind::View => IconName::Eye,
            ObjectKind::MaterializedView => IconName::Layers,
            ObjectKind::Function => IconName::Braces,
        }
    }
}

/// Events emitted by [`QuickSearchModal`] to the workspace.
pub enum QuickSearchEvent {
    Select(QuickSearchEntry),
    Close,
}

impl EventEmitter<QuickSearchEvent> for QuickSearchModal {}

/// Fuzzy-score `query` against a table's `(name, schema, database)`.
/// Returns `Some(score)` (higher is better) when matched, or `None` when not matched.
pub fn score_table_match(query: &str, name: &str, schema: &str, database: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(0);
    }

    let name_l = name.to_ascii_lowercase();
    let qualified = format!("{}.{}", schema.to_ascii_lowercase(), name_l);
    let full = format!("{}.{}", database.to_ascii_lowercase(), qualified);

    if name_l == q {
        return Some(10_000);
    }
    if name_l.starts_with(&q) {
        return Some(8_000 - (name_l.len() as i32));
    }
    if let Some(pos) = name_l.find(&q) {
        let boundary_bonus = if pos == 0 || name_l.as_bytes()[pos - 1] == b'_' {
            600
        } else {
            0
        };
        return Some(6_000 + boundary_bonus - (pos as i32 * 10) - (name_l.len() as i32));
    }
    if qualified.starts_with(&q) {
        return Some(5_000 - (qualified.len() as i32));
    }
    if let Some(pos) = qualified.find(&q) {
        return Some(4_000 - (pos as i32 * 10) - (qualified.len() as i32));
    }
    if let Some(pos) = full.find(&q) {
        return Some(3_000 - (pos as i32 * 10) - (full.len() as i32));
    }

    // Subsequence fuzzy match on table name first, then qualified name.
    if let Some(sub) = fuzzy_subsequence_score(&q, &name_l) {
        return Some(2_000 + sub);
    }
    fuzzy_subsequence_score(&q, &qualified).map(|sub| 1_000 + sub)
}

fn fuzzy_subsequence_score(query: &str, target: &str) -> Option<i32> {
    let mut score = 0i32;
    let mut consecutive = 0i32;
    let mut prev_matched_ix: Option<usize> = None;
    let target_bytes = target.as_bytes();
    let mut t_ix = 0usize;

    for q_byte in query.as_bytes() {
        let mut found = None;
        while t_ix < target_bytes.len() {
            if target_bytes[t_ix] == *q_byte {
                found = Some(t_ix);
                t_ix += 1;
                break;
            }
            t_ix += 1;
        }
        let pos = found?;
        if prev_matched_ix.is_some_and(|prev| prev + 1 == pos) {
            consecutive += 1;
            score += 25 * consecutive;
        } else {
            consecutive = 0;
            score += 10;
        }
        if pos == 0 || matches!(target_bytes[pos - 1], b'_' | b'.' | b'-') {
            score += 40;
        }
        prev_matched_ix = Some(pos);
    }

    Some(score - (target_bytes.len() as i32))
}

fn format_row_estimate(rows: i64) -> String {
    if rows < 0 {
        return String::new();
    }
    if rows >= 1_000_000 {
        format!("~{:.1}M rows", rows as f64 / 1_000_000.0)
    } else if rows >= 1_000 {
        format!("~{:.1}k rows", rows as f64 / 1_000.0)
    } else {
        format!("~{rows} rows")
    }
}

/// Command-palette overlay for jumping directly to any table/view.
pub struct QuickSearchModal {
    search_input: Entity<InputState>,
    entries: Vec<QuickSearchEntry>,
    filtered: Vec<usize>,
    selected_ix: usize,
    is_loading: bool,
    has_connections: bool,
    _input_sub: Subscription,
}

impl QuickSearchModal {
    pub fn new(
        entries: Vec<QuickSearchEntry>,
        is_loading: bool,
        has_connections: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Jump to table or view… (type name or schema.table)")
        });
        search_input.update(cx, |state, cx| {
            state.focus(window, cx);
        });

        let input_sub = cx.subscribe(
            &search_input,
            |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.refilter(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.confirm_selected(cx);
                }
                _ => {}
            },
        );

        let mut modal = Self {
            search_input,
            entries,
            filtered: Vec::new(),
            selected_ix: 0,
            is_loading,
            has_connections,
            _input_sub: input_sub,
        };
        modal.refilter(cx);
        modal
    }

    /// Merge newly indexed entries from background schema loading without losing user input.
    pub fn merge_entries(
        &mut self,
        new_entries: Vec<QuickSearchEntry>,
        still_loading: bool,
        cx: &mut Context<Self>,
    ) {
        for entry in new_entries {
            let exists = self.entries.iter().any(|e| e.key() == entry.key());
            if !exists {
                self.entries.push(entry);
            }
        }
        self.is_loading = still_loading;
        self.refilter(cx);
        cx.notify();
    }

    fn refilter(&mut self, cx: &App) {
        let query = self.search_input.read(cx).value().to_string();
        let mut scored: Vec<(usize, i32, bool, String, String)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| {
                let score = score_table_match(&query, &entry.name, &entry.schema, &entry.database)?;
                Some((
                    ix,
                    score,
                    entry.is_active_context,
                    entry.name.to_ascii_lowercase(),
                    entry.schema.to_ascii_lowercase(),
                ))
            })
            .collect();

        scored.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.cmp(&b.3))
                .then_with(|| a.4.cmp(&b.4))
        });

        self.filtered = scored.into_iter().map(|(ix, ..)| ix).collect();
        if self.selected_ix >= self.filtered.len() {
            self.selected_ix = 0;
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.filtered.is_empty() {
            return;
        }
        let len = self.filtered.len() as isize;
        let next = (self.selected_ix as isize + delta).rem_euclid(len) as usize;
        self.selected_ix = next;
        cx.notify();
    }

    fn confirm_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(&entry_ix) = self.filtered.get(self.selected_ix)
            && let Some(entry) = self.entries.get(entry_ix).cloned()
        {
            cx.emit(QuickSearchEvent::Select(entry));
        }
    }

    fn select_index(&mut self, filtered_ix: usize, cx: &mut Context<Self>) {
        if let Some(&entry_ix) = self.filtered.get(filtered_ix)
            && let Some(entry) = self.entries.get(entry_ix).cloned()
        {
            cx.emit(QuickSearchEvent::Select(entry));
        }
    }
}

impl Render for QuickSearchModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let total = self.filtered.len();
        let count_text = if self.is_loading {
            if total > 0 {
                format!("{total} · Indexing…")
            } else {
                "Indexing tables…".to_string()
            }
        } else if total == 1 {
            "1 match".to_string()
        } else {
            format!("{total} matches")
        };

        // Render up to 100 top-ranked matches so filtering stays instant even on huge schemas.
        let visible_limit = 100usize;
        let visible_rows: Vec<(usize, QuickSearchEntry)> = self
            .filtered
            .iter()
            .take(visible_limit)
            .enumerate()
            .filter_map(|(pos, &entry_ix)| self.entries.get(entry_ix).cloned().map(|e| (pos, e)))
            .collect();

        let selected_ix = self.selected_ix;

        div()
            .id("quick-search-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(84.))
            .bg(gpui::black().opacity(0.45))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.emit(QuickSearchEvent::Close);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "up" => {
                        this.move_selection(-1, cx);
                        cx.stop_propagation();
                    }
                    "down" => {
                        this.move_selection(1, cx);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        cx.emit(QuickSearchEvent::Close);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .id("quick-search-card")
                    .v_flex()
                    .w(px(600.))
                    .max_w(px(680.))
                    .rounded(px(10.))
                    .bg(theme.popover)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    // Search header
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .px_3()
                            .py_2p5()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                Icon::new(IconName::Search)
                                    .size_4()
                                    .flex_none()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.search_input).small().appearance(false),
                                ),
                            )
                            .child(
                                Label::new(count_text)
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    // Results list
                    .child(if visible_rows.is_empty() {
                        let empty_msg = if !self.has_connections {
                            "Connect to a database first to search tables."
                        } else if self.is_loading {
                            "Loading schemas and tables…"
                        } else if self.entries.is_empty() {
                            "No tables or views found in connected databases."
                        } else {
                            "No matching tables or views."
                        };
                        div()
                            .v_flex()
                            .w_full()
                            .py_8()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Table2)
                                    .size_5()
                                    .text_color(theme.muted_foreground.opacity(0.6)),
                            )
                            .child(
                                Label::new(empty_msg)
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .id("quick-search-list")
                            .v_flex()
                            .w_full()
                            .max_h(px(380.))
                            .overflow_y_scrollbar()
                            .p_1p5()
                            .gap_0p5()
                            .children(visible_rows.into_iter().map(|(pos, entry)| {
                                let is_selected = pos == selected_ix;
                                let row_est = entry
                                    .estimated_rows
                                    .map(format_row_estimate)
                                    .filter(|s| !s.is_empty());
                                let context_label =
                                    format!("{} / {}", entry.connection_name, entry.database);

                                div()
                                    .id(SharedString::from(format!("qs-row-{pos}")))
                                    .h_flex()
                                    .w_full()
                                    .px_2p5()
                                    .py_2()
                                    .gap_2()
                                    .items_center()
                                    .justify_between()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .when(is_selected, |el| el.bg(theme.primary.opacity(0.16)))
                                    .when(!is_selected, |el| {
                                        el.hover(|s| s.bg(theme.secondary.opacity(0.85)))
                                    })
                                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                        if this.selected_ix != pos {
                                            this.selected_ix = pos;
                                            cx.notify();
                                        }
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_index(pos, cx);
                                    }))
                                    .child(
                                        div()
                                            .h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                Icon::new(entry.kind_icon())
                                                    .size_3p5()
                                                    .flex_none()
                                                    .text_color(if is_selected {
                                                        theme.primary
                                                    } else {
                                                        theme.muted_foreground
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(theme.foreground)
                                                    .child(entry.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(entry.schema.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .flex_none()
                                            .gap_2()
                                            .items_center()
                                            .when_some(row_est, |el, est| {
                                                el.child(
                                                    Label::new(est)
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground),
                                                )
                                            })
                                            .child(
                                                Label::new(context_label)
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground),
                                            )
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(4.))
                                                    .bg(theme.secondary)
                                                    .text_size(px(10.))
                                                    .text_color(theme.muted_foreground)
                                                    .child(entry.kind_badge()),
                                            ),
                                    )
                            }))
                            .into_any_element()
                    })
                    // Footer shortcuts
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .gap_4()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(theme.border)
                            .bg(theme.secondary.opacity(0.4))
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child("↑↓ Navigate   ·   ↵ Jump to table   ·   Esc Close")
                            .child("Ctrl+K / Ctrl+P"),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn ranks_exact_prefix_substring_and_fuzzy_matches() {
        let exact = score_table_match("posts", "posts", "public", "app").unwrap();
        let prefix = score_table_match("post", "posts", "public", "app").unwrap();
        let sub = score_table_match("log", "audit_logs", "public", "app").unwrap();
        let fuzzy = score_table_match("alg", "audit_logs", "public", "app").unwrap();
        let qual = score_table_match("pub.pos", "posts", "public", "app").unwrap();

        assert!(exact > prefix);
        assert!(prefix > sub);
        assert!(sub > fuzzy);
        assert!(qual > 0);
        assert!(score_table_match("zzz", "audit_logs", "public", "app").is_none());
    }
}
