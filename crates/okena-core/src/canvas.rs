//! Canvas geometry shared by okena's canvases: the projects canvas and the
//! agent studio.
//!
//! Everything is in *canvas units* — pixels at 100% zoom — and pure, so
//! placement, edge anchoring and the pan/zoom transform can be tested without
//! a window. Drawing lives with each canvas; this is only the math.

/// The furthest a canvas zooms out.
pub const MIN_ZOOM: f32 = 0.25;
/// The furthest a canvas zooms in.
pub const MAX_ZOOM: f32 = 2.0;

/// A rectangle in canvas units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    /// Whether the two overlap by more than a touching edge.
    pub fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }
}

/// The curve an edge follows from `from` to `to`: leaving the side of `from`
/// that faces `to` and entering the facing side of `to`. Returns the start,
/// both control points and the end.
pub fn edge_curve(from: Rect, to: Rect) -> [(f32, f32); 4] {
    let (from_cx, from_cy) = from.center();
    let (to_cx, to_cy) = to.center();
    let (start, end) = if to_cx >= from_cx {
        ((from.right(), from_cy), (to.x, to_cy))
    } else {
        ((from.x, from_cy), (to.right(), to_cy))
    };
    let pull = ((end.0 - start.0).abs() / 2.0).max(40.0);
    let direction = if end.0 >= start.0 { 1.0 } else { -1.0 };
    [
        start,
        (start.0 + pull * direction, start.1),
        (end.0 - pull * direction, end.1),
        end,
    ]
}

/// The point at `t` (0 to 1) along a curve from [`edge_curve`].
pub fn curve_point(curve: [(f32, f32); 4], t: f32) -> (f32, f32) {
    let [p0, c1, c2, p3] = curve;
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    (
        a * p0.0 + b * c1.0 + c * c2.0 + d * p3.0,
        a * p0.1 + b * c1.1 + c * c2.1 + d * p3.1,
    )
}

/// The point halfway along a curve from [`edge_curve`], where its label goes.
pub fn curve_midpoint(curve: [(f32, f32); 4]) -> (f32, f32) {
    curve_point(curve, 0.5)
}

/// Which part of the canvas is on screen: the screen offset of the canvas
/// origin, and the zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        }
    }
}

impl View {
    pub fn to_screen(self, point: (f32, f32)) -> (f32, f32) {
        (point.0 * self.zoom + self.x, point.1 * self.zoom + self.y)
    }

    pub fn to_canvas(self, point: (f32, f32)) -> (f32, f32) {
        (
            (point.0 - self.x) / self.zoom,
            (point.1 - self.y) / self.zoom,
        )
    }

    pub fn rect_to_screen(self, rect: Rect) -> Rect {
        let (x, y) = self.to_screen((rect.x, rect.y));
        Rect {
            x,
            y,
            w: rect.w * self.zoom,
            h: rect.h * self.zoom,
        }
    }

    /// Zoom by `factor`, keeping the canvas point under the screen point
    /// `anchor` where it is — the way a map zooms toward the cursor.
    pub fn zoomed_at(self, factor: f32, anchor: (f32, f32)) -> View {
        let zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let under = self.to_canvas(anchor);
        View {
            x: anchor.0 - under.0 * zoom,
            y: anchor.1 - under.1 * zoom,
            zoom,
        }
    }

    /// The view that fits `content` into a screen of `size`, centred, with
    /// room around it, never zoomed in past 100%.
    pub fn fit(content: Rect, size: (f32, f32)) -> View {
        const MARGIN: f32 = 48.0;
        let usable = (
            (size.0 - 2.0 * MARGIN).max(1.0),
            (size.1 - 2.0 * MARGIN).max(1.0),
        );
        let zoom = (usable.0 / content.w.max(1.0))
            .min(usable.1 / content.h.max(1.0))
            .clamp(MIN_ZOOM, 1.0);
        let (cx, cy) = content.center();
        View {
            x: size.0 / 2.0 - cx * zoom,
            y: size.1 / 2.0 - cy * zoom,
            zoom,
        }
    }
}

/// The smallest rectangle around every card.
#[must_use]
pub fn content_bounds(cards: impl IntoIterator<Item = Rect>) -> Option<Rect> {
    cards.into_iter().reduce(|all, card| all.union(&card))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01
    }

    #[test]
    fn an_edge_leaves_the_side_facing_its_target() {
        let left = Rect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 40.0,
        };
        let right = Rect {
            x: 300.0,
            y: 200.0,
            w: 100.0,
            h: 40.0,
        };
        let forward = edge_curve(left, right);
        assert_eq!(forward[0], (100.0, 20.0));
        assert_eq!(forward[3], (300.0, 220.0));
        let backward = edge_curve(right, left);
        assert_eq!(backward[0], (300.0, 220.0));
        assert_eq!(backward[3], (100.0, 20.0));
        assert!(close(curve_midpoint(forward), (200.0, 120.0)));
        assert!(close(curve_point(forward, 0.0), forward[0]));
        assert!(close(curve_point(forward, 1.0), forward[3]));
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor_still() {
        let view = View {
            x: 40.0,
            y: -20.0,
            zoom: 1.0,
        };
        let cursor = (300.0, 200.0);
        let under = view.to_canvas(cursor);
        let zoomed = view.zoomed_at(1.5, cursor);
        assert!(close(zoomed.to_screen(under), cursor));
        assert_eq!(zoomed.zoom, 1.5);
        assert_eq!(view.zoomed_at(100.0, cursor).zoom, MAX_ZOOM);
        assert_eq!(view.zoomed_at(0.001, cursor).zoom, MIN_ZOOM);
    }

    #[test]
    fn fitting_centres_the_content_and_never_zooms_past_100_percent() {
        let small = Rect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 100.0,
        };
        let view = View::fit(small, (1000.0, 800.0));
        assert_eq!(view.zoom, 1.0);
        assert!(close(view.to_screen(small.center()), (500.0, 400.0)));

        let wide = Rect {
            x: -500.0,
            y: 0.0,
            w: 4000.0,
            h: 400.0,
        };
        let view = View::fit(wide, (1000.0, 800.0));
        assert!(view.zoom < 1.0);
        let left = view.to_screen((wide.x, wide.y)).0;
        let right = view.to_screen((wide.right(), wide.y)).0;
        assert!(left >= 0.0 && right <= 1000.0, "{left}..{right}");
    }

    #[test]
    fn content_bounds_covers_every_card() {
        let a = Rect {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
        };
        let b = Rect {
            x: 50.0,
            y: -20.0,
            w: 10.0,
            h: 10.0,
        };
        assert_eq!(
            content_bounds([a, b]),
            Some(Rect {
                x: 0.0,
                y: -20.0,
                w: 60.0,
                h: 30.0
            })
        );
        assert_eq!(content_bounds(Vec::new()), None);
    }
}
