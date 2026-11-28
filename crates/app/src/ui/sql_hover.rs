//! Rich SQL editor hover popup showing table/view schema metadata (column names, types,
//! PK/FK badges, nullability, and defaults) when hovering over a table name or alias.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use anyhow::Result;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{EditorState, HoverProvider, Rope};
use gpui_kit::component::label::Label;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{ColumnMeta, HoveredRelation, resolve_hovered_relation};

/// Shared hit-test regions for the active [`TableHoverOverlay`] so moving the pointer
/// from the hovered SQL identifier into the popup card keeps it open.
#[derive(Clone, Default)]
pub struct HoverZones {
    card: Rc<Cell<Option<Bounds<Pixels>>>>,
    keep_open: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl HoverZones {
    pub fn set(&self, card: Bounds<Pixels>, keep_open: Bounds<Pixels>) {
        self.card.set(Some(card));
        self.keep_open.set(Some(keep_open));
    }

    pub fn clear(&self) {
        self.card.set(None);
        self.keep_open.set(None);
    }

    pub fn card_contains(&self, pos: Point<Pixels>) -> bool {
        self.card.get().is_some_and(|b| b.contains(&pos))
    }

    pub fn keep_open_contains(&self, pos: Point<Pixels>) -> bool {
        self.keep_open.get().is_some_and(|b| b.contains(&pos))
    }
}

/// Resolved schema information displayed in the floating hover card.
#[derive(Clone, Debug)]
pub struct TableHoverInfo {
    pub symbol_range: Range<usize>,
    pub schema: String,
    pub table: String,
    pub kind_label: String,
    pub columns: Vec<ColumnMeta>,
}

/// Callback invoked by [`SqlHoverProvider`] when the pointer hovers over a SQL symbol.
pub type OnHoverCallback = Rc<dyn Fn(Option<HoveredRelation>, &mut App)>;

/// LSP [`HoverProvider`] wired into `EditorState::lsp_mut().hover_provider`.
///
/// Delegates to Queryn's custom [`TableHoverOverlay`] (returning `Ok(None)` so the default
/// plain-markdown popover does not also open).
pub struct SqlHoverProvider {
    on_hover: OnHoverCallback,
    zones: HoverZones,
}

impl SqlHoverProvider {
    pub fn new(on_hover: OnHoverCallback, zones: HoverZones) -> Self {
        Self { on_hover, zones }
    }
}

impl HoverProvider for SqlHoverProvider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<lsp_types::Hover>>> {
        let mouse_pos = window.mouse_position();
        if self.zones.card_contains(mouse_pos) {
            return Task::ready(Ok(None));
        }
        let sql = text.to_string();
        let resolved = resolve_hovered_relation(&sql, offset);
        if resolved.is_none() && self.zones.keep_open_contains(mouse_pos) {
            return Task::ready(Ok(None));
        }
        (self.on_hover)(resolved, cx);
        Task::ready(Ok(None))
    }
}

/// Floating GPUI element rendering a rich schema card anchored to the hovered table symbol.
pub struct TableHoverOverlay {
    id: ElementId,
    editor: Entity<EditorState>,
    info: TableHoverInfo,
    zones: HoverZones,
    on_dismiss: Rc<dyn Fn(&mut App)>,
}

impl TableHoverOverlay {
    pub fn new(
        id: impl Into<ElementId>,
        editor: Entity<EditorState>,
        info: TableHoverInfo,
        zones: HoverZones,
        on_dismiss: Rc<dyn Fn(&mut App)>,
    ) -> Self {
        Self {
            id: id.into(),
            editor,
            info,
            zones,
            on_dismiss,
        }
    }

    fn trigger_bounds(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.editor.read(cx).range_to_bounds(&self.info.symbol_range)
    }

    fn build_card(&self, max_rows_h: Pixels, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let col_count = self.info.columns.len();
        let subtitle = if self.info.schema.is_empty() {
            self.info.kind_label.clone()
        } else {
            format!("{} · {}", self.info.kind_label, self.info.schema)
        };
        let count_label = if col_count == 1 {
            "1 column".to_string()
        } else {
            format!("{col_count} columns")
        };

        let header = div()
            .h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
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
                        Icon::new(IconName::Table2)
                            .size_3p5()
                            .flex_none()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        Label::new(self.info.table.clone())
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground),
                    )
                    .child(
                        Label::new(subtitle)
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    ),
            )
            .child(
                Label::new(count_label)
                    .text_xs()
                    .text_color(theme.muted_foreground),
            );

        let rows = div()
            .id("table-hover-rows")
            .v_flex()
            .w_full()
            .max_h(max_rows_h)
            .overflow_y_scrollbar()
            .px_3()
            .py_1p5()
            .gap_0p5()
            .children(self.info.columns.iter().map(|col| {
                let default_label = col
                    .default_value
                    .as_deref()
                    .map(|d| format!("default {d}"));
                let show_not_null = !col.is_nullable
                    && !col.is_primary_key
                    && !col.is_foreign_key
                    && default_label.is_none();

                div()
                    .h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .text_xs()
                    .child(
                        div()
                            .w(px(128.))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .font_medium()
                            .text_color(theme.foreground)
                            .child(col.name.clone()),
                    )
                    .child(
                        div()
                            .w(px(172.))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(col.data_type.clone()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .when(col.is_primary_key, |el| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(4.))
                                        .bg(theme.warning.opacity(0.22))
                                        .text_size(px(10.))
                                        .font_semibold()
                                        .text_color(theme.warning)
                                        .flex_none()
                                        .child("PK"),
                                )
                            })
                            .when(col.is_foreign_key, |el| {
                                let target = col
                                    .foreign_target
                                    .as_deref()
                                    .map(|t| format!("→ {t}"));
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(4.))
                                        .bg(theme.info.opacity(0.22))
                                        .text_size(px(10.))
                                        .font_semibold()
                                        .text_color(theme.info)
                                        .flex_none()
                                        .child("FK"),
                                )
                                .when_some(target, |el, t| {
                                    el.child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .text_color(theme.muted_foreground)
                                            .child(t),
                                    )
                                })
                            })
                            .when(show_not_null, |el| {
                                el.child(
                                    Label::new("not null")
                                        .text_xs()
                                        .text_color(theme.muted_foreground),
                                )
                            })
                            .when_some(default_label, |el, def| {
                                el.child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .text_color(theme.muted_foreground)
                                        .child(def),
                                )
                            }),
                    )
            }));

        div()
            .id("table-hover-card")
            .v_flex()
            .w(px(580.))
            .occlude()
            .on_mouse_move(|_, _, cx| {
                cx.stop_propagation();
            })
            .rounded(px(8.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            .child(header)
            .child(rows)
            .into_any_element()
    }
}

pub struct TableHoverLayoutState {
    bounds: Bounds<Pixels>,
    element: Option<AnyElement>,
}

impl Element for TableHoverOverlay {
    type RequestLayoutState = TableHoverLayoutState;
    type PrepaintState = ();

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
        let Some(trigger_bounds) = self.trigger_bounds(cx) else {
            return (
                div().into_any_element().request_layout(window, cx),
                TableHoverLayoutState {
                    bounds: Bounds::default(),
                    element: None,
                },
            );
        };

        const EDGE: Pixels = px(12.);
        const GAP: Pixels = px(2.);
        const HEADER_EST_H: Pixels = px(38.);
        let win_size = window.bounds().size;
        let space_below = (win_size.height - trigger_bounds.bottom() - GAP - EDGE).max(px(0.));
        let space_above = (trigger_bounds.top() - GAP - EDGE).max(px(0.));
        let place_above = space_below < px(240.) && space_above > space_below;
        let avail_h = if place_above {
            space_above
        } else {
            space_below
        };
        let max_rows_h = (avail_h - HEADER_EST_H).clamp(px(160.), px(520.));

        let mut popover = deferred(self.build_card(max_rows_h, cx))
            .with_priority(100)
            .into_any_element();

        let popover_size = popover.layout_as_root(AvailableSpace::min_size(), window, cx);

        // Prefer placing directly below the hovered word (matching the design), flipping above
        // only when space below is tight and there is more room above.
        let mut x = trigger_bounds.left();
        if x + popover_size.width + EDGE > win_size.width {
            x = (win_size.width - popover_size.width - EDGE).max(EDGE);
        }
        let y = if place_above {
            (trigger_bounds.top() - popover_size.height - GAP).max(EDGE)
        } else {
            (trigger_bounds.bottom() + GAP)
                .min((win_size.height - popover_size.height - EDGE).max(EDGE))
        };

        let bounds = Bounds {
            origin: point(x, y),
            size: popover_size,
        };
        let union = trigger_bounds.union(&bounds);
        let keep_open = Bounds {
            origin: point(union.origin.x - px(6.), union.origin.y - px(6.)),
            size: size(union.size.width + px(12.), union.size.height + px(12.)),
        };
        self.zones.set(bounds, keep_open);

        let mut empty = div().into_any_element();
        let layout_id = empty.request_layout(window, cx);
        (
            layout_id,
            TableHoverLayoutState {
                bounds,
                element: Some(popover),
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let bounds = layout.bounds;
        if let Some(popover) = layout.element.as_mut() {
            window.with_absolute_element_offset(bounds.origin, |window| {
                popover.prepaint(window, cx);
            });
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bounds = layout.bounds;
        let Some(popover) = layout.element.as_mut() else {
            return;
        };
        popover.paint(window, cx);

        let dismiss_click = self.on_dismiss.clone();
        let zones_click = self.zones.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, _, _, cx| {
            if !bounds.contains(&event.position) {
                zones_click.clear();
                dismiss_click(cx);
            }
        });

        let trigger_bounds = self.trigger_bounds(cx).unwrap_or(bounds);
        // Include a small padded bridge so moving the pointer from the word down into
        // the popup card keeps it open smoothly.
        let union = trigger_bounds.union(&bounds);
        let keep_open = Bounds {
            origin: point(union.origin.x - px(6.), union.origin.y - px(6.)),
            size: size(union.size.width + px(12.), union.size.height + px(12.)),
        };
        self.zones.set(bounds, keep_open);

        let dismiss_move = self.on_dismiss.clone();
        let zones_move = self.zones.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
            if event.pressed_button.is_none() && !keep_open.contains(&event.position) {
                zones_move.clear();
                dismiss_move(cx);
            }
        });
    }
}
