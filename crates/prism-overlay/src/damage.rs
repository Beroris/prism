//! What of the overlay has to be drawn again when something changes.
//!
//! A frame is described as a [`Scene`]: the part of the screen that's lit, and the things drawn
//! over it. Comparing a frame with the last one gives the areas that differ ([`changed`]), and
//! only those are drawn and sent to the screen. On a 4K monitor a pen stroke then costs a few
//! thousand pixels a frame rather than eight million.
//!
//! Things drawn over the screen are see-through at their edges, so none can be drawn twice, or
//! in part. [`settle`] sees to that: a thing that's touched at all has its whole area drawn
//! afresh, from the ground up.

use prism_core::doc::{self, Shape};
use prism_core::{IRect, Pt};
use std::hash::Hasher;

/// The things drawn over the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The shape being drawn, moved or typed.
    Sketch,
    /// The outline round the region or the window under the pointer.
    Frame,
    /// The dashes round the shape that's picked.
    Picked,
    /// The dashes round text being typed, and its caret.
    Editing,
    Size,
    Magnifier,
    Toolbar,
    Palette,
    Tooltip,
    /// What to do, at the top of the screen.
    Hint,
    /// The size of the brush, for a moment after it changes.
    Brush,
}

/// One thing drawn over the screen, as it is in a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub kind: Kind,
    /// Together these hold every pixel it draws.
    pub areas: Vec<IRect>,
    /// Different whenever it looks different (see [`look`]).
    pub look: u64,
}

/// Everything a frame shows.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    /// What isn't dimmed: the region, or the window a click would pick.
    pub bright: Option<IRect>,
    /// Nothing is chosen yet, so the bright area is a little dimmed too.
    pub hovering: bool,
    /// In the order they're drawn.
    pub parts: Vec<Part>,
}

/// A number for how something looks, from whatever that depends on: `look(format_args!(…))`.
pub fn look(on: std::fmt::Arguments) -> u64 {
    struct Hash(std::collections::hash_map::DefaultHasher);
    impl std::fmt::Write for Hash {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0.write(text.as_bytes());
            Ok(())
        }
    }
    let mut hash = Hash(Default::default());
    let _ = std::fmt::write(&mut hash, on);
    hash.0.finish()
}

/// The areas that differ between two frames.
pub fn changed(before: &Scene, now: &Scene) -> Vec<IRect> {
    let mut out = Vec::new();
    match (before.bright, now.bright) {
        (Some(a), Some(b)) if before.hovering == now.hovering => {
            out.extend(a.minus(&b));
            out.extend(b.minus(&a));
        }
        (a, b) => out.extend(a.into_iter().chain(b)),
    }
    let differing = |these: &Scene, those: &Scene| -> Vec<IRect> {
        these.parts.iter().filter(|part| !those.parts.contains(part)).flat_map(|part| part.areas.iter().copied()).collect()
    };
    out.extend(differing(before, now));
    out.extend(differing(now, before));
    out
}

/// Grow `areas` until every one of `parts` is either wholly inside them or not touched at all,
/// and join up areas where that costs next to nothing. Says which parts are inside.
pub fn settle(areas: &mut Vec<IRect>, parts: &[Part], bounds: IRect) -> Vec<bool> {
    let mut inside = vec![false; parts.len()];
    loop {
        for area in areas.iter_mut() {
            *area = area.intersect(&bounds);
        }
        join(areas);
        let mut grew = false;
        for (part, inside) in parts.iter().zip(&mut inside) {
            if *inside || !part.areas.iter().any(|a| areas.iter().any(|b| !a.intersect(b).is_empty())) {
                continue;
            }
            *inside = true;
            for area in part.areas.iter().map(|a| a.intersect(&bounds)).filter(|a| !a.is_empty()) {
                if !areas.iter().any(|b| b.intersect(&area) == area) {
                    areas.push(area);
                    grew = true;
                }
            }
        }
        if !grew {
            return inside;
        }
    }
}

/// Pixels it's worth drawing for nothing to have one area rather than two.
const JOIN_SLACK: i64 = 4096;

fn size(r: &IRect) -> i64 {
    r.w as i64 * r.h as i64
}

/// Add `more` to the areas a buffer has still to be given, keeping the list short.
pub fn gather(areas: &mut Vec<IRect>, more: &[IRect]) {
    areas.extend_from_slice(more);
    join(areas);
    if areas.len() > 64 {
        *areas = vec![areas.iter().fold(IRect::default(), |all, a| all.union(a))];
    }
}

/// Drop empty areas, and join any two that together are hardly smaller than the area round both.
fn join(areas: &mut Vec<IRect>) {
    areas.retain(|a| !a.is_empty());
    let mut i = 0;
    while i < areas.len() {
        let with = (i + 1..areas.len()).find(|&j| size(&areas[i].union(&areas[j])) <= size(&areas[i]) + size(&areas[j]) + JOIN_SLACK);
        match with {
            Some(j) => {
                areas[i] = areas[i].union(&areas[j]);
                areas.swap_remove(j);
                // It's bigger now: it may join one it didn't before.
                i = 0;
            }
            None => i += 1,
        }
    }
}

/// The four sides of a frame `reach` pixels to either side of the edge of `r`.
pub fn rim(r: IRect, reach: i32) -> Vec<IRect> {
    let outer = r.inflate(reach);
    let inner = r.inflate(-reach);
    if inner.is_empty() { vec![outer] } else { outer.minus(&inner) }
}

/// How far apart the pieces a long, thin shape is covered with are.
const PIECE: f32 = 160.0;

/// Areas that hold everything `shape` draws. A long line across the screen is covered by small
/// areas along it, not by one the size of the screen.
pub fn shape_areas(shape: &Shape) -> Vec<IRect> {
    let round = |a: Pt, b: Pt, reach: f32| prism_core::FRect::spanning(a, b).inflate(reach).to_irect();
    let along = |a: Pt, b: Pt, reach: f32| -> Vec<IRect> {
        let n = ((b.x - a.x).abs().max((b.y - a.y).abs()) / PIECE).ceil().clamp(1.0, 64.0);
        let at = |i: f32| Pt::new(a.x + (b.x - a.x) * i / n, a.y + (b.y - a.y) * i / n);
        (0..n as usize).map(|i| round(at(i as f32), at(i as f32 + 1.0), reach)).collect()
    };
    match shape {
        Shape::Rect { a, b, style } if !style.fill => {
            rim(prism_core::FRect::spanning(*a, *b).to_irect(), (style.width / 2.0).ceil() as i32 + 3)
        }
        Shape::Ellipse { a, b, style } if !style.fill => {
            let (cx, cy, rx, ry) = ((a.x + b.x) / 2.0, (a.y + b.y) / 2.0, (a.x - b.x).abs() / 2.0, (a.y - b.y).abs() / 2.0);
            // The quarter points are among these, so each piece only curves one way and its two
            // ends are its corners.
            const PIECES: usize = 32;
            let at = |i: usize| {
                let t = i as f32 / PIECES as f32 * std::f32::consts::TAU;
                Pt::new(cx + rx * t.cos(), cy + ry * t.sin())
            };
            (0..PIECES).map(|i| round(at(i), at(i + 1), style.width / 2.0 + 3.0)).collect()
        }
        Shape::Line { a, b, style } => along(*a, *b, style.width / 2.0 + 3.0),
        Shape::Arrow { a, b, style } => {
            let mut areas = along(*a, *b, style.width / 2.0 + 3.0);
            // The head's back corners are further from its tip than it is long.
            areas.push(round(*b, *b, doc::arrow_head(style.width) * 1.12 + 4.0));
            areas
        }
        // Text may spill a few pixels past the size it measures.
        _ => vec![shape_area(shape)],
    }
}

/// One area that holds everything `shape` draws.
pub fn shape_area(shape: &Shape) -> IRect {
    shape.bounds().inflate(4.0).to_irect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use prism_core::{Image, Rgba, Style};
    use prism_core::render::{Canvas, NoText};

    const BOUNDS: IRect = IRect::new(0, 0, 1000, 800);

    fn part(kind: Kind, area: IRect, look: u64) -> Part {
        Part { kind, areas: vec![area], look }
    }

    #[test]
    fn nothing_changed_means_nothing_to_draw() {
        let scene = Scene { bright: Some(IRect::new(10, 10, 500, 500)), hovering: false, parts: vec![part(Kind::Size, IRect::new(10, 0, 60, 20), 1)] };
        assert!(changed(&scene, &scene.clone()).is_empty());
        assert_eq!(settle(&mut Vec::new(), &scene.parts, BOUNDS), [false]);
    }

    #[test]
    fn a_region_that_moves_changes_only_where_it_no_longer_or_newly_is() {
        let before = Scene { bright: Some(IRect::new(100, 100, 400, 300)), ..Scene::default() };
        let now = Scene { bright: Some(IRect::new(110, 100, 400, 300)), ..Scene::default() };
        assert_eq!(changed(&before, &now), [IRect::new(100, 100, 10, 300), IRect::new(500, 100, 10, 300)]);
        // Chosen now, where a click would have picked it before: all of it is lit differently.
        let hovering = Scene { hovering: true, ..now.clone() };
        assert!(changed(&hovering, &now).contains(&IRect::new(110, 100, 400, 300)));
    }

    #[test]
    fn a_part_touched_at_all_is_drawn_whole_and_so_is_what_that_touches() {
        let parts = [
            part(Kind::Frame, IRect::new(0, 0, 100, 100), 0),
            part(Kind::Toolbar, IRect::new(90, 90, 300, 40), 0),
            part(Kind::Tooltip, IRect::new(700, 700, 50, 20), 0),
        ];
        let mut areas = vec![IRect::new(5, 5, 2, 2)];
        assert_eq!(settle(&mut areas, &parts, BOUNDS), [true, true, false]);
        for part in &parts[..2] {
            for y in part.areas[0].y..part.areas[0].bottom() {
                for x in part.areas[0].x..part.areas[0].right() {
                    assert!(areas.iter().any(|a| a.contains(x, y)), "{x}, {y} of {:?}", part.kind);
                }
            }
        }
    }

    #[test]
    fn areas_hold_everything_their_shape_draws() {
        let style = |width: f32, fill: bool| Style { color: Rgba::RED, width, fill };
        for width in doc::WIDTHS {
            for (a, b) in [((40.0, 50.0), (900.0, 700.0)), ((880.0, 60.0), (120.0, 90.0)), ((300.0, 300.0), (304.0, 520.0)), ((200.0, 200.0), (212.5, 209.5)), ((100.0, 100.0), (776.0, 281.0)), ((700.0, 700.0), (560.0, 90.0))] {
                let (a, b) = (Pt::new(a.0, a.1), Pt::new(b.0, b.1));
                let pts = vec![a, Pt::new(a.x, b.y), Pt::new(b.x, a.y), b];
                for shape in [
                    Shape::Rect { a, b, style: style(width, false) },
                    Shape::Rect { a, b, style: style(width, true) },
                    Shape::Ellipse { a, b, style: style(width, false) },
                    Shape::Ellipse { a, b, style: style(width, true) },
                    Shape::Line { a, b, style: style(width, false) },
                    Shape::Arrow { a, b, style: style(width, false) },
                    Shape::Pen { pts: pts.clone(), style: style(width, false) },
                    Shape::Highlighter { pts: pts.clone(), style: style(width, false) },
                    Shape::Counter { center: a, n: 1, style: style(width, false) },
                ] {
                    let mut img = Image::new(BOUNDS.w as u32, BOUNDS.h as u32);
                    Canvas::new(&mut img.data, img.w, img.h, (0, 0)).unwrap().draw(&shape, &NoText);
                    let (areas, whole) = (shape_areas(&shape), shape_area(&shape));
                    for (i, _) in img.data.chunks_exact(4).enumerate().filter(|(_, p)| p[3] != 0) {
                        let (x, y) = (i as i32 % BOUNDS.w, i as i32 / BOUNDS.w);
                        assert!(areas.iter().any(|r| r.contains(x, y)) && whole.contains(x, y), "{x}, {y} of {shape:?}");
                    }
                }
            }
        }
    }
}
