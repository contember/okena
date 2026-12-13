//! What okena's canvases share beyond the geometry: the pointer's pan/drag
//! state machine, scroll-to-pan and zoom, edge painting and the toolbar's
//! buttons. Used by the projects canvas and the agent studio.
//!
//! The math is `okena_core::canvas`, re-exported here so a canvas imports
//! one module.

use crate::ui::tokens::ui_text_ms;
use gpui::prelude::*;
use gpui::*;
use okena_core::theme::ThemeColors;

pub use okena_core::canvas::{
    MAX_ZOOM, MIN_ZOOM, Rect, View, content_bounds, curve_midpoint, curve_point, edge_curve,
};

/// How far the pointer moves before a press on a card is a drag, not a click.
pub const DRAG_THRESHOLD: f32 = 3.0;

/// What the pointer is doing with a canvas. `K` names a card.
#[derive(Default)]
pub enum Drag<K> {
    #[default]
    None,
    /// Moving the whole canvas.
    Pan {
        from: (f32, f32),
        start: View,
    },
    /// Moving one card. `at` is where it is now, in canvas units.
    Card {
        key: K,
        from: (f32, f32),
        start: (f32, f32),
        at: (f32, f32),
        moved: bool,
        shift: bool,
    },
}

/// How a press ended.
#[derive(Debug, PartialEq)]
pub enum DragEnd<K> {
    /// Nothing was pressed.
    Nothing,
    /// The canvas was panned: the view is worth saving.
    Panned,
    /// A card was moved to `at`, in canvas units.
    Moved { key: K, at: (f32, f32) },
    /// A card was pressed and let go without moving: a click.
    Clicked { key: K, shift: bool },
}


impl<K> Drag<K> {
    /// A press on the background at `from` (canvas-local screen pixels).
    pub fn pan(from: (f32, f32), view: View) -> Self {
        Drag::Pan { from, start: view }
    }

    /// A press on card `key`, whose origin is `origin`.
    pub fn card(key: K, from: (f32, f32), origin: (f32, f32), shift: bool) -> Self {
        Drag::Card {
            key,
            from,
            start: origin,
            at: origin,
            moved: false,
            shift,
        }
    }

    /// The pointer is at `now`. Pans `view`, or moves the card once past the
    /// drag threshold. Returns whether anything visible changed.
    pub fn move_to(&mut self, now: (f32, f32), view: &mut Option<View>) -> bool {
        let zoom = view.map_or(1.0, |v| v.zoom);
        match self {
            Drag::None => false,
            Drag::Pan { from, start } => {
                *view = Some(View {
                    x: start.x + now.0 - from.0,
                    y: start.y + now.1 - from.1,
                    zoom: start.zoom,
                });
                true
            }
            Drag::Card {
                from,
                start,
                at,
                moved,
                ..
            } => {
                let (dx, dy) = (now.0 - from.0, now.1 - from.1);
                if !*moved && dx.abs().max(dy.abs()) < DRAG_THRESHOLD {
                    return false;
                }
                *moved = true;
                *at = (start.0 + dx / zoom, start.1 + dy / zoom);
                true
            }
        }
    }

    /// The pointer was let go.
    pub fn end(&mut self) -> DragEnd<K> {
        match std::mem::replace(self, Drag::None) {
            Drag::None => DragEnd::Nothing,
            Drag::Pan { .. } => DragEnd::Panned,
            Drag::Card {
                key,
                at,
                moved: true,
                ..
            } => DragEnd::Moved { key, at },
            Drag::Card { key, shift, .. } => DragEnd::Clicked { key, shift },
        }
    }

    /// The card being dragged and where it is, once it has moved.
    pub fn dragged(&self) -> Option<(&K, (f32, f32))> {
        match self {
            Drag::Card {
                key,
                at,
                moved: true,
                ..
            } => Some((key, *at)),
            _ => None,
        }
    }
}

/// The view after a scroll at `local` (canvas-local screen pixels): a pan,
/// or with ⌘/Ctrl held a zoom around the pointer.
pub fn scrolled(view: View, event: &ScrollEvent, local: (f32, f32)) -> View {
    let delta = event.delta.pixel_delta(px(17.0));
    let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
    if event.modifiers.platform || event.modifiers.control {
        let factor = (1.0 + dy * 0.01).clamp(0.5, 2.0);
        view.zoomed_at(factor, local)
    } else {
        View {
            x: view.x + dx,
            y: view.y + dy,
            ..view
        }
    }
}

/// One edge, ready to paint in canvas-relative screen space.
pub struct Stroke {
    pub curve: [(f32, f32); 4],
    pub color: u32,
    pub dashed: bool,
    /// Line width in pixels.
    pub width: f32,
    /// Whether an arrowhead marks the end.
    pub arrow: bool,
}

/// Paint one edge, with its arrowhead at the end when it has one.
pub fn paint_stroke(window: &mut Window, origin: Point<Pixels>, stroke: &Stroke) {
    const STEPS: usize = 24;
    let head_len = 5.0 + stroke.width * 1.5;
    let at = |p: (f32, f32)| point(origin.x + px(p.0), origin.y + px(p.1));
    let color = Hsla::from(rgb(stroke.color));

    let mut line = PathBuilder::stroke(px(stroke.width));
    if stroke.dashed {
        line = line.dash_array(&[px(6.0), px(4.0)]);
    }
    line.move_to(at(stroke.curve[0]));
    for step in 1..=STEPS {
        line.line_to(at(curve_point(stroke.curve, step as f32 / STEPS as f32)));
    }
    if let Ok(path) = line.build() {
        window.paint_path(path, color);
    }
    if !stroke.arrow {
        return;
    }

    let end = stroke.curve[3];
    let before = curve_point(stroke.curve, 0.92);
    let (dx, dy) = (end.0 - before.0, end.1 - before.1);
    let length = (dx * dx + dy * dy).sqrt().max(0.001);
    let (ux, uy) = (dx / length, dy / length);
    let base = (end.0 - ux * head_len, end.1 - uy * head_len);
    let mut head = PathBuilder::fill();
    head.move_to(at(end));
    head.line_to(at((
        base.0 - uy * head_len * 0.5,
        base.1 + ux * head_len * 0.5,
    )));
    head.line_to(at((
        base.0 + uy * head_len * 0.5,
        base.1 - ux * head_len * 0.5,
    )));
    head.close();
    if let Ok(path) = head.build() {
        window.paint_path(path, color);
    }
}

/// A button on a canvas's floating toolbar.
pub fn toolbar_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    t: &ThemeColors,
    cx: &App,
) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .bg(rgb(t.bg_secondary))
        .border_1()
        .border_color(rgb(t.border))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(t.bg_hover)))
        .text_size(ui_text_ms(cx))
        .text_color(rgb(t.text_primary))
        .child(label.into())
}

/// Quiet text on a canvas's toolbar.
pub fn muted(text: impl Into<SharedString>, t: &ThemeColors, cx: &App) -> Div {
    div()
        .text_size(ui_text_ms(cx))
        .text_color(rgb(t.text_muted))
        .child(text.into())
}

#[cfg(test)]
mod tests {
    use super::{Drag, DragEnd, View};

    #[test]
    fn a_press_that_does_not_move_is_a_click() {
        let mut view = Some(View::default());
        let mut drag = Drag::card("a", (10.0, 10.0), (0.0, 0.0), true);
        assert!(!drag.move_to((11.0, 11.0), &mut view));
        assert_eq!(
            drag.end(),
            DragEnd::Clicked {
                key: "a",
                shift: true
            }
        );
    }

    #[test]
    fn a_card_moves_in_canvas_units_once_past_the_threshold() {
        let mut view = Some(View {
            x: 0.0,
            y: 0.0,
            zoom: 2.0,
        });
        let mut drag = Drag::card("a", (0.0, 0.0), (100.0, 100.0), false);
        assert!(drag.move_to((20.0, 10.0), &mut view));
        assert_eq!(drag.dragged(), Some((&"a", (110.0, 105.0))));
        assert_eq!(
            drag.end(),
            DragEnd::Moved {
                key: "a",
                at: (110.0, 105.0)
            }
        );
        assert!(matches!(drag, Drag::None));
    }

    #[test]
    fn panning_moves_the_view_and_keeps_the_zoom() {
        let start = View {
            x: 5.0,
            y: 5.0,
            zoom: 0.5,
        };
        let mut view = Some(start);
        let mut drag: Drag<&str> = Drag::pan((0.0, 0.0), start);
        assert!(drag.move_to((30.0, -10.0), &mut view));
        assert_eq!(
            view,
            Some(View {
                x: 35.0,
                y: -5.0,
                zoom: 0.5
            })
        );
        assert_eq!(drag.end(), DragEnd::Panned);
    }
}
