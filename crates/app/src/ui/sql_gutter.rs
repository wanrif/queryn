//! Left-side SQL editor gutter showing a clickable ▶ Play icon on the starting line
//! of each SQL statement so users can run any individual query with one click.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::EditorState;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{SqlStatement, split_statements};

/// Callback invoked when the user clicks a statement's ▶ gutter button.
pub type OnRunStatement = Rc<dyn Fn(String, &mut App)>;

/// Statement start byte (first non-whitespace byte) paired with its executable SQL text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementAnchor {
    pub first_token_byte: usize,
    pub sql: String,
}

/// Extract each SQL statement's first non-whitespace byte offset for gutter positioning.
pub fn extract_statement_anchors(sql: &str) -> Vec<StatementAnchor> {
    let stmts: Vec<SqlStatement> = split_statements(sql);
    stmts
        .into_iter()
        .map(|stmt| {
            let slice = sql.get(stmt.start_byte..stmt.end_byte).unwrap_or("");
            let leading_ws = slice.find(|c: char| !c.is_whitespace()).unwrap_or(0);
            StatementAnchor {
                first_token_byte: stmt.start_byte + leading_ws,
                sql: stmt.text,
            }
        })
        .collect()
}

/// Gutter element rendered immediately to the left of the SQL [`Editor`], placing a clickable
/// ▶ Play icon aligned with the starting line of every SQL statement.
pub struct SqlRunGutter {
    id: ElementId,
    editor: Entity<EditorState>,
    can_run: bool,
    on_run: OnRunStatement,
}

impl SqlRunGutter {
    pub fn new(
        id: impl Into<ElementId>,
        editor: Entity<EditorState>,
        can_run: bool,
        on_run: OnRunStatement,
    ) -> Self {
        Self {
            id: id.into(),
            editor,
            can_run,
            on_run,
        }
    }
}

pub struct SqlRunGutterPrepaint {
    buttons: Vec<AnyElement>,
}

impl Element for SqlRunGutter {
    type RequestLayoutState = ();
    type PrepaintState = SqlRunGutterPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = px(22.).into();
        style.size.height = relative(1.).into();
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let sql = self.editor.read(cx).value().to_string();
        let anchors = extract_statement_anchors(&sql);
        let theme = cx.theme();
        let icon_color = if self.can_run {
            theme.info
        } else {
            theme.muted_foreground.opacity(0.35)
        };
        let hover_bg = theme.info.opacity(0.18);
        let can_run = self.can_run;

        let mut buttons = Vec::new();
        for (ix, anchor) in anchors.into_iter().enumerate() {
            let range = anchor.first_token_byte..anchor.first_token_byte;
            let Some(line_bounds) = self.editor.read(cx).range_to_bounds(&range) else {
                continue;
            };
            // Skip statements scrolled outside the visible editor vertical bounds.
            if line_bounds.bottom() < bounds.top() || line_bounds.top() > bounds.bottom() {
                continue;
            }

            let btn_size = px(18.);
            let x = bounds.left() + (bounds.size.width - btn_size) / 2.0;
            let y = line_bounds.top() + (line_bounds.size.height - btn_size) / 2.0;
            let sql_to_run = anchor.sql;
            let on_run = self.on_run.clone();

            let mut btn = div()
                .id(SharedString::from(format!("gutter-run-{}-{ix}", self.id)))
                .h_flex()
                .items_center()
                .justify_center()
                .size(btn_size)
                .rounded(px(4.))
                .when(can_run, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, _, cx| {
                            on_run(sql_to_run.clone(), cx);
                        })
                })
                .child(
                    Icon::new(IconName::Play)
                        .size(px(11.))
                        .text_color(icon_color),
                )
                .into_any_element();

            btn.layout_as_root(AvailableSpace::min_size(), window, cx);
            window.with_absolute_element_offset(point(x, y), |window| {
                btn.prepaint(window, cx);
            });
            buttons.push(btn);
        }

        SqlRunGutterPrepaint { buttons }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bg = cx.theme().background;
        window.paint_quad(fill(bounds, bg));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for btn in &mut prepaint.buttons {
                btn.paint(window, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn extracts_first_token_offsets_for_multiple_statements() {
        let sql = "SELECT 1;\n\n   SELECT * FROM users;\n-- comment\nDELETE FROM logs;";
        let anchors = extract_statement_anchors(sql);
        assert_eq!(anchors.len(), 3);
        assert_eq!(
            &sql[anchors[0].first_token_byte..anchors[0].first_token_byte + 6],
            "SELECT"
        );
        assert_eq!(
            &sql[anchors[1].first_token_byte..anchors[1].first_token_byte + 6],
            "SELECT"
        );
        assert_eq!(
            &sql[anchors[2].first_token_byte..anchors[2].first_token_byte + 2],
            "--"
        );
    }
}
