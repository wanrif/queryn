use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use queryn_core::{DbConnection, ErdGraph, ErdTableNode, ForeignKeyEdge};

use crate::runtime;

const CARD_WIDTH: f32 = 280.0;
const CARD_HEADER_H: f32 = 32.0;
const CARD_ROW_H: f32 = 22.0;
const CARD_PADDING_V: f32 = 8.0;
const MAX_VISIBLE_COLS: usize = 24;
const GAP_X: f32 = 140.0;
const GAP_Y: f32 = 44.0;
const CANVAS_PAD: f32 = 48.0;
const MIN_ZOOM: f32 = 0.4;
const MAX_ZOOM: f32 = 1.8;

/// Abbreviate verbose PostgreSQL type names so ERD cards stay clean and readable.
fn short_pg_type(ty: &str) -> &str {
    match ty {
        "timestamp with time zone" => "timestamptz",
        "timestamp without time zone" => "timestamp",
        "time with time zone" => "timetz",
        "time without time zone" => "time",
        "character varying" => "varchar",
        "double precision" => "float8",
        "boolean" => "bool",
        "integer" => "int4",
        "bigint" => "int8",
        "smallint" => "int2",
        other => other,
    }
}

#[derive(Clone, Debug)]
enum DragMode {
    PanCanvas {
        start_mouse: Point<Pixels>,
        start_pan: Point<f32>,
    },
    MoveCard {
        table_name: String,
        start_mouse: Point<Pixels>,
        start_pos: Point<f32>,
    },
}

/// Events emitted by [`ErdView`].
#[derive(Clone, Debug)]
pub enum ErdViewEvent {
    CloseRequested,
}

impl EventEmitter<ErdViewEvent> for ErdView {}

/// Interactive, free-roam Entity-Relationship Diagram (ERD) viewer for PostgreSQL.
///
/// Supports click-and-drag panning across the canvas, dragging individual table cards,
/// scroll-wheel / toolbar zoom, and live foreign-key Bezier connectors.
pub struct ErdView {
    database: String,
    schema: String,
    focus_table: Option<String>,
    connection: Option<Arc<dyn DbConnection>>,
    graph: Option<ErdGraph>,
    selected_table: Option<String>,
    hovered_table: Option<String>,
    /// World-space `(x, y)` top-left position for each table card.
    card_positions: HashMap<String, Point<f32>>,
    /// Viewport pan offset in screen pixels.
    pan: Point<f32>,
    /// Viewport zoom factor (`MIN_ZOOM..=MAX_ZOOM`).
    zoom: f32,
    drag_mode: Option<DragMode>,
    loading: bool,
    error: Option<String>,
}

impl ErdView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            database: String::new(),
            schema: String::new(),
            focus_table: None,
            connection: None,
            graph: None,
            selected_table: None,
            hovered_table: None,
            card_positions: HashMap::new(),
            pan: point(0.0, 0.0),
            zoom: 1.0,
            drag_mode: None,
            loading: false,
            error: None,
        }
    }

    pub fn load_erd(
        &mut self,
        connection: Arc<dyn DbConnection>,
        database: String,
        schema: String,
        focus_table: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.connection = Some(connection.clone());
        self.database = database;
        self.schema = schema.clone();
        self.focus_table = focus_table.clone();
        self.selected_table = focus_table.clone();
        self.hovered_table = None;
        self.graph = None;
        self.card_positions.clear();
        self.pan = point(0.0, 0.0);
        self.zoom = 1.0;
        self.drag_mode = None;
        self.error = None;
        self.loading = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = runtime::run_on_tokio(async move {
                connection
                    .build_erd_graph(&schema, focus_table.as_deref())
                    .await
            })
            .await;

            let _ = this.update(cx, |view, cx| {
                view.loading = false;
                match res {
                    Ok(graph) => {
                        view.card_positions = Self::compute_initial_positions(&graph);
                        view.graph = Some(graph);
                    }
                    Err(err) => {
                        view.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_full_schema(&mut self, cx: &mut Context<Self>) {
        let Some(conn) = self.connection.clone() else {
            return;
        };
        let db = self.database.clone();
        let schema = self.schema.clone();
        let next_focus = if self.focus_table.is_some() {
            None
        } else {
            self.selected_table.clone()
        };
        self.load_erd(conn, db, schema, next_focus, cx);
    }

    fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.pan = point(0.0, 0.0);
        self.zoom = 1.0;
        if let Some(graph) = &self.graph {
            self.card_positions = Self::compute_initial_positions(graph);
        }
        cx.notify();
    }

    fn adjust_zoom(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.zoom = (self.zoom + delta).clamp(MIN_ZOOM, MAX_ZOOM);
        cx.notify();
    }

    fn card_height(tbl: &ErdTableNode) -> f32 {
        let shown_rows = tbl.columns.len().min(MAX_VISIBLE_COLS)
            + usize::from(tbl.columns.len() > MAX_VISIBLE_COLS);
        CARD_HEADER_H + CARD_PADDING_V + shown_rows as f32 * CARD_ROW_H + 6.0
    }

    /// Compute a clean, relationship-aware layout:
    /// - Focused table view: 3-column hub (Referencing children | Focus Table | Referenced parents).
    /// - Full schema view: Layered topological layout (Parents → Children left-to-right) with
    ///   barycenter vertical sorting to minimize edge crossings, and standalone tables placed
    ///   neatly below the connected graph.
    fn compute_initial_positions(graph: &ErdGraph) -> HashMap<String, Point<f32>> {
        let heights: HashMap<&str, f32> = graph
            .tables
            .iter()
            .map(|t| (t.name.as_str(), Self::card_height(t)))
            .collect();

        if let Some(focus) = graph.focus_table.as_deref() {
            return Self::layout_focused_hub(focus, &graph.tables, &graph.edges, &heights);
        }

        Self::layout_full_schema(&graph.tables, &graph.edges, &heights)
    }

    fn layout_focused_hub(
        focus: &str,
        tables: &[ErdTableNode],
        edges: &[ForeignKeyEdge],
        heights: &HashMap<&str, f32>,
    ) -> HashMap<String, Point<f32>> {
        let mut parents: Vec<String> = Vec::new();
        let mut children: Vec<String> = Vec::new();
        let mut seen_parents = HashSet::new();
        let mut seen_children = HashSet::new();

        for e in edges {
            if e.from_table == focus
                && e.to_table != focus
                && seen_parents.insert(e.to_table.clone())
            {
                parents.push(e.to_table.clone());
            }
            if e.to_table == focus
                && e.from_table != focus
                && seen_children.insert(e.from_table.clone())
            {
                children.push(e.from_table.clone());
            }
        }
        parents.sort();
        children.retain(|c| !seen_parents.contains(c));
        children.sort();

        // Any remaining tables not directly classified go to the right column.
        for t in tables {
            if t.name != focus
                && !seen_parents.contains(&t.name)
                && !seen_children.contains(&t.name)
            {
                parents.push(t.name.clone());
            }
        }

        let col_height = |names: &[String]| -> f32 {
            if names.is_empty() {
                return 0.0;
            }
            let sum: f32 = names
                .iter()
                .map(|n| heights.get(n.as_str()).copied().unwrap_or(140.0))
                .sum();
            sum + (names.len().saturating_sub(1) as f32) * GAP_Y
        };

        let left_h = col_height(&children);
        let center_h = heights.get(focus).copied().unwrap_or(160.0);
        let right_h = col_height(&parents);
        let total_h = left_h.max(center_h).max(right_h);

        let mut positions = HashMap::with_capacity(tables.len());
        let has_left = !children.is_empty();
        let left_x = CANVAS_PAD;
        let center_x = if has_left {
            CANVAS_PAD + CARD_WIDTH + GAP_X
        } else {
            CANVAS_PAD
        };
        let right_x = center_x + CARD_WIDTH + GAP_X;

        // Place left column (children referencing focus) vertically centered.
        let mut y = CANVAS_PAD + (total_h - left_h) * 0.5;
        for name in &children {
            let h = heights.get(name.as_str()).copied().unwrap_or(140.0);
            positions.insert(name.clone(), point(left_x, y));
            y += h + GAP_Y;
        }

        // Place focus table in the center column, vertically centered.
        positions.insert(
            focus.to_string(),
            point(center_x, CANVAS_PAD + (total_h - center_h) * 0.5),
        );

        // Place right column (parents referenced by focus) vertically centered.
        let mut y = CANVAS_PAD + (total_h - right_h) * 0.5;
        for name in &parents {
            let h = heights.get(name.as_str()).copied().unwrap_or(140.0);
            positions.insert(name.clone(), point(right_x, y));
            y += h + GAP_Y;
        }

        positions
    }

    fn layout_full_schema(
        tables: &[ErdTableNode],
        edges: &[ForeignKeyEdge],
        heights: &HashMap<&str, f32>,
    ) -> HashMap<String, Point<f32>> {
        let table_set: HashSet<&str> = tables.iter().map(|t| t.name.as_str()).collect();
        let mut connected: HashSet<&str> = HashSet::new();
        // Directed graph: parent (referenced) -> child (referencing) so layers read left-to-right.
        let mut outgoing: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut incoming: HashMap<&str, Vec<&str>> = HashMap::new();

        for e in edges {
            let from = e.from_table.as_str();
            let to = e.to_table.as_str();
            if from != to && table_set.contains(from) && table_set.contains(to) {
                connected.insert(from);
                connected.insert(to);
                outgoing.entry(to).or_default().push(from);
                incoming.entry(from).or_default().push(to);
            }
        }

        // Assign topological layers via longest-path relaxation (capped to handle FK cycles).
        let mut layer: HashMap<&str, usize> = connected.iter().map(|&n| (n, 0)).collect();
        let max_layers = connected.len().min(6);
        for _ in 0..max_layers {
            let mut changed = false;
            for (&parent, kids) in &outgoing {
                let parent_layer = layer[parent];
                for &child in kids {
                    let candidate = (parent_layer + 1).min(max_layers);
                    if candidate > layer[child] {
                        layer.insert(child, candidate);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        // Group connected tables by layer.
        let num_layers = layer.values().copied().max().map_or(0, |m| m + 1);
        let mut layers: Vec<Vec<String>> = vec![Vec::new(); num_layers];
        for (&name, &l) in &layer {
            layers[l].push(name.to_string());
        }
        for col in &mut layers {
            // In layer 0, put highest-degree hubs near the top; otherwise alphabetical initially.
            col.sort_by(|a, b| {
                let deg_a = outgoing.get(a.as_str()).map_or(0, Vec::len);
                let deg_b = outgoing.get(b.as_str()).map_or(0, Vec::len);
                deg_b.cmp(&deg_a).then_with(|| a.cmp(b))
            });
        }

        // One barycenter sweep across layers 1..num_layers to reduce edge crossings.
        let mut positions = HashMap::with_capacity(tables.len());
        let mut y_center: HashMap<String, f32> = HashMap::new();
        let mut max_connected_bottom = CANVAS_PAD;

        for (l_idx, col) in layers.iter_mut().enumerate() {
            if l_idx > 0 {
                col.sort_by(|a, b| {
                    let avg_y = |name: &str| -> f32 {
                        let Some(parents) = incoming.get(name) else {
                            return f32::MAX;
                        };
                        let mut sum = 0.0;
                        let mut count = 0usize;
                        for &p in parents {
                            if let Some(&yc) = y_center.get(p) {
                                sum += yc;
                                count += 1;
                            }
                        }
                        if count > 0 {
                            sum / count as f32
                        } else {
                            f32::MAX
                        }
                    };
                    avg_y(a)
                        .partial_cmp(&avg_y(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.cmp(b))
                });
            }

            let x = CANVAS_PAD + l_idx as f32 * (CARD_WIDTH + GAP_X);
            let mut y = CANVAS_PAD;
            for name in col.iter() {
                let h = heights.get(name.as_str()).copied().unwrap_or(140.0);
                positions.insert(name.clone(), point(x, y));
                y_center.insert(name.clone(), y + h * 0.5);
                y += h + GAP_Y;
            }
            max_connected_bottom = max_connected_bottom.max(y);
        }

        // Place standalone (unconnected) tables neatly in a compact grid below the connected graph.
        let mut standalone: Vec<&ErdTableNode> = tables
            .iter()
            .filter(|t| !connected.contains(t.name.as_str()))
            .collect();
        standalone.sort_by(|a, b| a.name.cmp(&b.name));

        if !standalone.is_empty() {
            let start_y = if connected.is_empty() {
                CANVAS_PAD
            } else {
                max_connected_bottom + GAP_Y
            };
            let cols = standalone.len().clamp(1, 4);
            let mut col_y = vec![start_y; cols];
            for (idx, tbl) in standalone.into_iter().enumerate() {
                let c = idx % cols;
                let x = CANVAS_PAD + c as f32 * (CARD_WIDTH + GAP_X * 0.6);
                let y = col_y[c];
                let h = heights.get(tbl.name.as_str()).copied().unwrap_or(140.0);
                positions.insert(tbl.name.clone(), point(x, y));
                col_y[c] = y + h + GAP_Y;
            }
        }

        positions
    }
}

fn active_relation_columns(
    active_table: Option<&str>,
    edges: &[ForeignKeyEdge],
) -> (HashSet<(String, String)>, HashSet<String>) {
    let mut cols = HashSet::new();
    let mut related_tables = HashSet::new();
    let Some(active) = active_table else {
        return (cols, related_tables);
    };
    for edge in edges {
        if edge.from_table == active || edge.to_table == active {
            cols.insert((edge.from_table.clone(), edge.from_column.clone()));
            cols.insert((edge.to_table.clone(), edge.to_column.clone()));
            if edge.from_table != active {
                related_tables.insert(edge.from_table.clone());
            }
            if edge.to_table != active {
                related_tables.insert(edge.to_table.clone());
            }
        }
    }
    (cols, related_tables)
}

fn column_anchor_y(node: &ErdTableNode, top_y: f32, col_name: &str, zoom: f32) -> f32 {
    if let Some(ix) = node.columns.iter().position(|c| c.name == col_name) {
        let clamped = ix.min(MAX_VISIBLE_COLS.saturating_sub(1));
        top_y
            + (CARD_HEADER_H
                + CARD_PADDING_V * 0.5
                + clamped as f32 * CARD_ROW_H
                + CARD_ROW_H * 0.5)
                * zoom
    } else {
        top_y + CARD_HEADER_H * 0.5 * zoom
    }
}

impl Render for ErdView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let title = match &self.focus_table {
            Some(t) => format!("ERD — {}.{}.{}", self.database, self.schema, t),
            None => format!("ERD — {}.{} (Full Schema)", self.database, self.schema),
        };
        let stats = self
            .graph
            .as_ref()
            .map(|g| {
                format!(
                    "{} table(s) · {} FK relationship(s)",
                    g.tables.len(),
                    g.edges.len()
                )
            })
            .unwrap_or_default();
        let zoom_pct = (self.zoom * 100.0).round() as i32;
        let is_dragging = self.drag_mode.is_some();

        div()
            .v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            // Top bar
            .child(
                div()
                    .h_flex()
                    .h(px(44.))
                    .px_4()
                    .gap_3()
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
                                Icon::new(IconName::Network)
                                    .size_4()
                                    .text_color(theme.primary),
                            )
                            .child(Label::new(title).text_sm().font_semibold())
                            .child(
                                Label::new(stats)
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Button::new("erd-zoom-out")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ZoomOut)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adjust_zoom(-0.15, cx);
                                    })),
                            )
                            .child(
                                Label::new(format!("{zoom_pct}%"))
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                Button::new("erd-zoom-in")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ZoomIn)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adjust_zoom(0.15, cx);
                                    })),
                            )
                            .child(
                                Button::new("erd-reset-view")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::RotateCcw)
                                    .label("Reset")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reset_view(cx);
                                    })),
                            )
                            .when(
                                self.focus_table.is_some() || self.selected_table.is_some(),
                                |el| {
                                    let label = if self.focus_table.is_some() {
                                        "Show Full Schema"
                                    } else {
                                        "Focus Selected Table"
                                    };
                                    el.child(
                                        Button::new("erd-toggle-scope")
                                            .secondary()
                                            .small()
                                            .icon(IconName::Maximize2)
                                            .label(label)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_full_schema(cx);
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("erd-back")
                                    .primary()
                                    .small()
                                    .icon(IconName::ArrowLeft)
                                    .label("Back to Editor")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ErdViewEvent::CloseRequested);
                                    })),
                            ),
                    ),
            )
            // Interactive free-roam viewport
            .child(if self.loading {
                div()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(
                        Label::new("Introspecting tables and foreign keys…")
                            .text_sm()
                            .text_color(theme.muted_foreground),
                    )
                    .into_any_element()
            } else if let Some(err) = &self.error {
                div()
                    .flex_1()
                    .p_6()
                    .child(
                        div()
                            .p_3()
                            .rounded(px(6.))
                            .bg(theme.danger.opacity(0.12))
                            .border_1()
                            .border_color(theme.danger)
                            .child(Label::new(err.clone()).text_xs().text_color(theme.danger)),
                    )
                    .into_any_element()
            } else if let Some(graph) = self.graph.clone() {
                if graph.tables.is_empty() {
                    div()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .child(
                            Label::new("No tables found in this schema.")
                                .text_sm()
                                .text_color(theme.muted_foreground),
                        )
                        .into_any_element()
                } else {
                    let zoom = self.zoom;
                    let pan = self.pan;
                    let card_w = CARD_WIDTH * zoom;
                    let node_map: HashMap<String, ErdTableNode> = graph
                        .tables
                        .iter()
                        .map(|t| (t.name.clone(), t.clone()))
                        .collect();

                    let active_table = self
                        .hovered_table
                        .clone()
                        .or_else(|| self.selected_table.clone());
                    let (active_rel_cols, related_tables) =
                        active_relation_columns(active_table.as_deref(), &graph.edges);
                    let edges_for_paint = graph.edges.clone();
                    let positions_for_paint = self.card_positions.clone();
                    let nodes_for_paint = node_map.clone();
                    let active_for_paint = active_table.clone();
                    let accent_color = theme.info;
                    let normal_edge_color = theme.muted_foreground.opacity(0.55);
                    let dot_grid_color = theme.border.opacity(0.45);

                    let edge_canvas = canvas(
                        move |_bounds, _window, _cx| (),
                        move |bounds, _, window, _cx| {
                            let origin = bounds.origin;

                            // Paint subtle panning dot grid so free-roam movement feels grounded.
                            let step = (28.0 * zoom).clamp(14.0, 56.0);
                            let offset_x = pan.x.rem_euclid(step);
                            let offset_y = pan.y.rem_euclid(step);
                            let max_w: f32 = bounds.size.width.into();
                            let max_h: f32 = bounds.size.height.into();
                            let mut gx = offset_x;
                            while gx < max_w {
                                let mut gy = offset_y;
                                while gy < max_h {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(origin.x + px(gx), origin.y + px(gy)),
                                            size(px(1.5), px(1.5)),
                                        ),
                                        dot_grid_color,
                                    ));
                                    gy += step;
                                }
                                gx += step;
                            }

                            // Paint FK Bezier curves in screen space (world * zoom + pan).
                            for edge in &edges_for_paint {
                                let (Some(from_world), Some(to_world)) = (
                                    positions_for_paint.get(&edge.from_table),
                                    positions_for_paint.get(&edge.to_table),
                                ) else {
                                    continue;
                                };
                                let (Some(from_node), Some(to_node)) = (
                                    nodes_for_paint.get(&edge.from_table),
                                    nodes_for_paint.get(&edge.to_table),
                                ) else {
                                    continue;
                                };

                                let fx = from_world.x * zoom + pan.x;
                                let fy = from_world.y * zoom + pan.y;
                                let tx = to_world.x * zoom + pan.x;
                                let ty = to_world.y * zoom + pan.y;

                                let y1 = column_anchor_y(from_node, fy, &edge.from_column, zoom);
                                let y2 = column_anchor_y(to_node, ty, &edge.to_column, zoom);

                                let (x1, x2, ctrl_dx) = if fx + card_w < tx {
                                    (fx + card_w, tx, 42.0 * zoom)
                                } else if tx + card_w < fx {
                                    (fx, tx + card_w, -42.0 * zoom)
                                } else {
                                    (fx + card_w, tx + card_w, 48.0 * zoom)
                                };

                                let same_col = (fx - tx).abs() < card_w * 0.5;
                                let p1 = point(origin.x + px(x1), origin.y + px(y1));
                                let p2 = point(origin.x + px(x2), origin.y + px(y2));
                                let c1 = point(origin.x + px(x1 + ctrl_dx), origin.y + px(y1));
                                let c2 = point(
                                    origin.x
                                        + px(if same_col {
                                            x2 + ctrl_dx
                                        } else {
                                            x2 - ctrl_dx
                                        }),
                                    origin.y + px(y2),
                                );

                                let is_highlighted = active_for_paint.as_deref()
                                    == Some(edge.from_table.as_str())
                                    || active_for_paint.as_deref()
                                        == Some(edge.to_table.as_str());
                                let stroke_color = if is_highlighted {
                                    accent_color
                                } else {
                                    normal_edge_color
                                };
                                let width = if is_highlighted { px(2.2) } else { px(1.4) };

                                let mut builder = PathBuilder::stroke(width);
                                builder.move_to(p1);
                                builder.cubic_bezier_to(p2, c1, c2);
                                if let Ok(path) = builder.build() {
                                    window.paint_path(path, stroke_color);
                                }

                                let dot_bounds = Bounds::new(
                                    point(p2.x - px(3.5), p2.y - px(3.5)),
                                    size(px(7.), px(7.)),
                                );
                                window.paint_quad(
                                    fill(dot_bounds, stroke_color).corner_radii(px(4.)),
                                );
                            }
                        },
                    )
                    .size_full();

                    let header_font = px((12.0 * zoom).clamp(7.0, 20.0));
                    let row_font = px((11.0 * zoom).clamp(6.5, 18.0));
                    let badge_font = px((9.5 * zoom).clamp(6.0, 15.0));
                    let pad_x = px((10.0 * zoom).clamp(4.0, 16.0));
                    let card_radius = px((8.0 * zoom).clamp(3.0, 12.0));
                    let show_types = zoom >= 0.65;
                    let show_col_count = zoom >= 0.6;

                    let cards = graph.tables.iter().map(|tbl| {
                        let world_pos = self
                            .card_positions
                            .get(&tbl.name)
                            .copied()
                            .unwrap_or(point(CANVAS_PAD, CANVAS_PAD));
                        let sx = world_pos.x * zoom + pan.x;
                        let sy = world_pos.y * zoom + pan.y;

                        let is_selected = self.selected_table.as_deref() == Some(tbl.name.as_str());
                        let is_hovered = self.hovered_table.as_deref() == Some(tbl.name.as_str());
                        let is_related = related_tables.contains(&tbl.name);
                        let is_focus = self.focus_table.as_deref() == Some(tbl.name.as_str());
                        let name_for_down = tbl.name.clone();
                        let name_for_hover = tbl.name.clone();
                        let tbl_name_for_cols = tbl.name.clone();
                        let extra_cols = tbl.columns.len().saturating_sub(MAX_VISIBLE_COLS);

                        div()
                            .id(SharedString::from(format!("erd-card-{}", tbl.name)))
                            .absolute()
                            .left(px(sx))
                            .top(px(sy))
                            .w(px(card_w))
                            .overflow_hidden()
                            .rounded(card_radius)
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(if is_hovered || is_selected || is_focus {
                                theme.primary
                            } else if is_related {
                                theme.info.opacity(0.75)
                            } else {
                                theme.border
                            })
                            .shadow_sm()
                            .cursor_grab()
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    if this.hovered_table.as_deref()
                                        != Some(name_for_hover.as_str())
                                    {
                                        this.hovered_table = Some(name_for_hover.clone());
                                        cx.notify();
                                    }
                                } else if this.hovered_table.as_deref()
                                    == Some(name_for_hover.as_str())
                                {
                                    this.hovered_table = None;
                                    cx.notify();
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.selected_table = Some(name_for_down.clone());
                                    let current_pos = this
                                        .card_positions
                                        .get(&name_for_down)
                                        .copied()
                                        .unwrap_or(point(CANVAS_PAD, CANVAS_PAD));
                                    this.drag_mode = Some(DragMode::MoveCard {
                                        table_name: name_for_down.clone(),
                                        start_mouse: ev.position,
                                        start_pos: current_pos,
                                    });
                                    cx.notify();
                                }),
                            )
                            // Table header
                            .child(
                                div()
                                    .h_flex()
                                    .h(px(CARD_HEADER_H * zoom))
                                    .px(pad_x)
                                    .gap(px((6.0 * zoom).max(2.0)))
                                    .items_center()
                                    .justify_between()
                                    .overflow_hidden()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .bg(if is_selected || is_focus {
                                        theme.primary.opacity(0.16)
                                    } else {
                                        theme.secondary
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(header_font)
                                            .font_semibold()
                                            .child(tbl.name.clone()),
                                    )
                                    .when(show_col_count, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .whitespace_nowrap()
                                                .text_size(badge_font)
                                                .text_color(theme.muted_foreground)
                                                .child(format!("{} cols", tbl.columns.len())),
                                        )
                                    }),
                            )
                            // Column rows
                            .child(
                                div()
                                    .v_flex()
                                    .py(px((4.0 * zoom).max(1.0)))
                                    .overflow_hidden()
                                    .children(tbl.columns.iter().take(MAX_VISIBLE_COLS).map(
                                        |col| {
                                            let is_active_rel = active_rel_cols
                                                .contains(&(tbl_name_for_cols.clone(), col.name.clone()));
                                            let badge = if col.is_primary_key && col.is_foreign_key
                                            {
                                                Some(("PK/FK", theme.warning))
                                            } else if col.is_primary_key {
                                                Some(("PK", theme.warning))
                                            } else if col.is_foreign_key {
                                                Some((
                                                    "FK",
                                                    if is_active_rel {
                                                        theme.info
                                                    } else {
                                                        theme.primary
                                                    },
                                                ))
                                            } else {
                                                None
                                            };

                                            div()
                                                .h_flex()
                                                .h(px(CARD_ROW_H * zoom))
                                                .px(pad_x)
                                                .gap(px((8.0 * zoom).max(3.0)))
                                                .items_center()
                                                .justify_between()
                                                .overflow_hidden()
                                                .when(is_active_rel, |el| {
                                                    el.bg(theme.info.opacity(0.18))
                                                        .border_l_2()
                                                        .border_color(theme.info)
                                                })
                                                .child(
                                                    div()
                                                        .h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .gap(px((5.0 * zoom).max(2.0)))
                                                        .items_center()
                                                        .when_some(badge, |el, (txt, color)| {
                                                            el.child(
                                                                div()
                                                                    .flex_none()
                                                                    .whitespace_nowrap()
                                                                    .text_size(badge_font)
                                                                    .font_semibold()
                                                                    .text_color(color)
                                                                    .child(txt),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .overflow_hidden()
                                                                .whitespace_nowrap()
                                                                .text_size(row_font)
                                                                .when(is_active_rel, |el| {
                                                                    el.font_semibold()
                                                                        .text_color(theme.foreground)
                                                                })
                                                                .child(col.name.clone()),
                                                        ),
                                                )
                                                .when(show_types, |el| {
                                                    el.child(
                                                        div()
                                                            .flex_none()
                                                            .max_w(px(card_w * 0.40))
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_size(row_font)
                                                            .text_color(if is_active_rel {
                                                                theme.info
                                                            } else {
                                                                theme.muted_foreground
                                                            })
                                                            .child(
                                                                short_pg_type(&col.data_type)
                                                                    .to_string(),
                                                            ),
                                                    )
                                                })
                                        },
                                    ))
                                    .when(extra_cols > 0, |el| {
                                        el.child(
                                            div()
                                                .h(px(CARD_ROW_H * zoom))
                                                .px(pad_x)
                                                .items_center()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_size(row_font)
                                                .text_color(theme.muted_foreground)
                                                .child(format!("+ {extra_cols} more")),
                                        )
                                    }),
                            )
                    });

                    div()
                        .v_flex()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .id("erd-viewport")
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .overflow_hidden()
                                .when(is_dragging, |el| el.cursor_grabbing())
                                .when(!is_dragging, |el| el.cursor_grab())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                        this.drag_mode = Some(DragMode::PanCanvas {
                                            start_mouse: ev.position,
                                            start_pan: this.pan,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .on_mouse_down(
                                    MouseButton::Middle,
                                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                        this.drag_mode = Some(DragMode::PanCanvas {
                                            start_mouse: ev.position,
                                            start_pan: this.pan,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                    let Some(mode) = &this.drag_mode else {
                                        return;
                                    };
                                    if !ev.dragging() {
                                        this.drag_mode = None;
                                        cx.notify();
                                        return;
                                    }
                                    match mode {
                                        DragMode::PanCanvas {
                                            start_mouse,
                                            start_pan,
                                        } => {
                                            let dx: f32 = (ev.position.x - start_mouse.x).into();
                                            let dy: f32 = (ev.position.y - start_mouse.y).into();
                                            this.pan = point(start_pan.x + dx, start_pan.y + dy);
                                            cx.notify();
                                        }
                                        DragMode::MoveCard {
                                            table_name,
                                            start_mouse,
                                            start_pos,
                                        } => {
                                            let dx: f32 = (ev.position.x - start_mouse.x).into();
                                            let dy: f32 = (ev.position.y - start_mouse.y).into();
                                            let z = this.zoom.max(0.1);
                                            this.card_positions.insert(
                                                table_name.clone(),
                                                point(start_pos.x + dx / z, start_pos.y + dy / z),
                                            );
                                            cx.notify();
                                        }
                                    }
                                }))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if this.drag_mode.is_some() {
                                            this.drag_mode = None;
                                            cx.notify();
                                        }
                                    }),
                                )
                                .on_mouse_up(
                                    MouseButton::Middle,
                                    cx.listener(|this, _, _, cx| {
                                        if this.drag_mode.is_some() {
                                            this.drag_mode = None;
                                            cx.notify();
                                        }
                                    }),
                                )
                                .on_mouse_up_out(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        if this.drag_mode.is_some() {
                                            this.drag_mode = None;
                                            cx.notify();
                                        }
                                    }),
                                )
                                .on_scroll(cx.listener(
                                    |this, ev: &ScrollEvent, _, cx| {
                                        let delta = ev.delta.pixel_delta(px(24.));
                                        let dx: f32 = delta.x.into();
                                        let dy: f32 = delta.y.into();
                                        if ev.modifiers.control || ev.modifiers.platform {
                                            let step = if dy > 0.0 { 0.1 } else { -0.1 };
                                            this.adjust_zoom(step, cx);
                                        } else {
                                            this.pan = point(this.pan.x + dx, this.pan.y + dy);
                                            cx.notify();
                                        }
                                    },
                                ))
                                .child(div().absolute().inset_0().child(edge_canvas))
                                .children(cards),
                        )
                        .child(
                            div()
                                .h_flex()
                                .px_3()
                                .py_1p5()
                                .gap_3()
                                .items_center()
                                .justify_between()
                                .border_t_1()
                                .border_color(theme.border)
                                .bg(theme.secondary)
                                .child(
                                    Label::new(
                                        "Drag background to pan · Drag cards to move · Scroll to pan · Ctrl+Scroll to zoom",
                                    )
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                                )
                                .when(!graph.edges.is_empty(), |el| {
                                    el.child(
                                        div().h_flex().gap_3().children(
                                            graph.edges.iter().take(4).map(|e| {
                                                Label::new(format!(
                                                    "{}.{} → {}.{}",
                                                    e.from_table,
                                                    e.from_column,
                                                    e.to_table,
                                                    e.to_column
                                                ))
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                            }),
                                        ),
                                    )
                                }),
                        )
                        .into_any_element()
                }
            } else {
                div().flex_1().into_any_element()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn collects_active_relation_columns_for_both_sides() {
        let edges = vec![
            ForeignKeyEdge {
                constraint_name: "fk_org".into(),
                from_schema: "public".into(),
                from_table: "audit_logs".into(),
                from_column: "organization_id".into(),
                to_schema: "public".into(),
                to_table: "organization".into(),
                to_column: "id".into(),
            },
            ForeignKeyEdge {
                constraint_name: "fk_user".into(),
                from_schema: "public".into(),
                from_table: "audit_logs".into(),
                from_column: "actor_id".into(),
                to_schema: "public".into(),
                to_table: "user".into(),
                to_column: "id".into(),
            },
        ];

        let (cols, related) = active_relation_columns(Some("audit_logs"), &edges);
        assert!(cols.contains(&("audit_logs".into(), "organization_id".into())));
        assert!(cols.contains(&("audit_logs".into(), "actor_id".into())));
        assert!(cols.contains(&("organization".into(), "id".into())));
        assert!(cols.contains(&("user".into(), "id".into())));
        assert!(!cols.contains(&("audit_logs".into(), "id".into())));
        assert!(related.contains("organization"));
        assert!(related.contains("user"));

        let (org_cols, org_related) = active_relation_columns(Some("organization"), &edges);
        assert_eq!(org_cols.len(), 2);
        assert!(org_cols.contains(&("organization".into(), "id".into())));
        assert!(org_cols.contains(&("audit_logs".into(), "organization_id".into())));
        assert!(org_related.contains("audit_logs"));
        assert!(!org_related.contains("user"));
    }
}
