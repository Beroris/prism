//! The app icon, drawn in code so every size is crisp: the suite's dark tile, the four sides of a
//! screenshot selection in rose and, in white, the point being dragged. Geometry is in a
//! 1024-unit box, the same numbers as `assets/icon.svg`.
//! Used for the welcome and the update toast at runtime, and to generate the `.ico` files (see
//! `examples/make_ico.rs`).

use tiny_skia::{Color, FillRule, GradientStop, LineCap, LinearGradient, Paint, PathBuilder, Pixmap, Point, Rect, Shader, SpreadMode, Stroke, Transform};

/// The tile: graphite, a touch lighter at the top.
const TILE: [(u8, u8, u8); 2] = [(0x2F, 0x2F, 0x36), (0x19, 0x19, 0x1D)];
/// The selection's sides: rose, light at the top and deep at the bottom.
const ROSE: [(u8, u8, u8); 2] = [(0xFD, 0xA4, 0xAF), (0xF4, 0x3F, 0x5E)];
/// The point being dragged.
const POINT: (u8, u8, u8) = (0xF4, 0xF4, 0xF5);

/// The taskbar and tray sizes. They get a tile that fills more of the square and a bolder mark,
/// with no hairlines.
const SMALL_MAX: u32 = 24;
/// The selection's near corner, and how far its sides run.
const CORNER: f32 = 312.0;
const SPAN: f32 = 400.0;
/// How much of the selection is already out when the welcome's drag starts.
const DRAG_FROM: f32 = 0.65;
const SIDE_W: f32 = 88.0;

/// Draw the icon at `size`×`size` as **RGBA** premultiplied (tiny-skia's native order).
pub fn render_rgba(size: u32) -> Pixmap {
    render_dragged(size, 1.0)
}

/// The icon with its selection part way out, as a drag draws one: `dragged` runs from 0, where the
/// drag starts, to 1, the finished icon. The welcome animates it.
pub fn render_dragged(size: u32, dragged: f32) -> Pixmap {
    let mut pm = Pixmap::new(size, size).expect("icon size");
    let small = size <= SMALL_MAX;
    let (inset, mark_scale): (f32, f32) = if small { (28.0, 1.22) } else { (72.0, 1.1) };
    let unit = size as f32 / 1024.0;
    let to_px = Transform::from_scale(unit, unit);

    let side = 1024.0 - inset * 2.0;
    let radius = (side * 0.25).round();
    if let Some(p) = rounded_rect(inset, inset, side, side, radius) {
        let top = Color::from_rgba8(TILE[0].0, TILE[0].1, TILE[0].2, 255);
        let bottom = Color::from_rgba8(TILE[1].0, TILE[1].1, TILE[1].2, 255);
        pm.fill_path(&p, &paint(fade(inset, inset + side, top, bottom)), FillRule::Winding, to_px, None);
    }
    // A faint edge all round, and a brighter one that fades out by half way down.
    if !small {
        if let Some(p) = rounded_rect(inset + 2.0, inset + 2.0, side - 4.0, side - 4.0, radius - 2.0) {
            let hairline = Stroke { width: 4.0, ..Stroke::default() };
            pm.stroke_path(&p, &paint(Shader::SolidColor(white(0.07))), &hairline, to_px, None);
            let lit = fade(inset + 2.0, inset + 2.0 + (side - 4.0) / 2.0, white(0.16), white(0.0));
            pm.stroke_path(&p, &paint(lit), &hairline, to_px, None);
        }
    }

    // The mark, scaled about the middle of the square.
    let mark = Transform::from_translate(-512.0, -512.0).post_scale(mark_scale, mark_scale).post_translate(512.0, 512.0).post_concat(to_px);
    let near = CORNER;
    let far = CORNER + SPAN * (DRAG_FROM + (1.0 - DRAG_FROM) * dragged.clamp(0.0, 1.0));
    // Each side stops short of the corners. The two that meet at the dragged corner stop
    // shorter still, to leave room for the point.
    let (gap, point_gap) = (80.0, 164.0);
    let mut pb = PathBuilder::new();
    for (x1, y1, x2, y2) in [
        (near + gap, near, far - gap, near),
        (near, near + gap, near, far - gap),
        (far, near + gap, far, far - point_gap),
        (near + gap, far, far - point_gap, far),
    ] {
        pb.move_to(x1, y1);
        pb.line_to(x2, y2);
    }
    if let Some(p) = pb.finish() {
        let light = Color::from_rgba8(ROSE[0].0, ROSE[0].1, ROSE[0].2, 255);
        let deep = Color::from_rgba8(ROSE[1].0, ROSE[1].1, ROSE[1].2, 255);
        let stroke = Stroke { width: SIDE_W, line_cap: LineCap::Round, ..Stroke::default() };
        pm.stroke_path(&p, &paint(fade(230.0, 800.0, light, deep)), &stroke, mark, None);
    }
    let mut pb = PathBuilder::new();
    pb.push_circle(far - 26.0, far - 26.0, 76.0);
    if let Some(p) = pb.finish() {
        let point = Shader::SolidColor(Color::from_rgba8(POINT.0, POINT.1, POINT.2, 255));
        pm.fill_path(&p, &paint(point), FillRule::Winding, mark, None);
    }
    pm
}

fn paint(shader: Shader<'static>) -> Paint<'static> {
    Paint { shader, anti_alias: true, ..Paint::default() }
}

fn white(alpha: f32) -> Color {
    Color::from_rgba(1.0, 1.0, 1.0, alpha).unwrap_or(Color::TRANSPARENT)
}

/// A top-to-bottom fade from one colour at `y1` to another at `y2`.
fn fade(y1: f32, y2: f32, from: Color, to: Color) -> Shader<'static> {
    let stops = vec![GradientStop::new(0.0, from), GradientStop::new(1.0, to)];
    LinearGradient::new(Point::from_xy(0.0, y1), Point::from_xy(0.0, y2), stops, SpreadMode::Pad, Transform::identity()).unwrap_or(Shader::SolidColor(to))
}

/// Same icon as BGRA premultiplied, for Windows icon bitmaps.
pub fn render_bgra(size: u32) -> Vec<u8> {
    let mut data = render_rgba(size).take();
    data.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    data
}

pub fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    if r <= 0.0 {
        return Some(PathBuilder::from_rect(Rect::from_xywh(x, y, w, h)?));
    }
    // Cubic approximation of quarter circles.
    let k = r * 0.552_284_8;
    let (l, t, rr, b) = (x, y, x + w, y + h);
    let mut pb = PathBuilder::new();
    pb.move_to(l + r, t);
    pb.line_to(rr - r, t);
    pb.cubic_to(rr - r + k, t, rr, t + r - k, rr, t + r);
    pb.line_to(rr, b - r);
    pb.cubic_to(rr, b - r + k, rr - r + k, b, rr - r, b);
    pb.line_to(l + r, b);
    pb.cubic_to(l + r - k, b, l, b - r + k, l, b - r);
    pb.line_to(l, t + r);
    pb.cubic_to(l, t + r - k, l + r - k, t, l + r, t);
    pb.close();
    pb.finish()
}

/// Build a `.ico` file with PNG-compressed entries at the given sizes.
pub fn build_ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&sz| {
            let pm = render_rgba(sz);
            // ICO wants straight alpha; tiny-skia holds premultiplied.
            let mut straight = pm.take_demultiplied();
            let mut out = Vec::new();
            {
                let mut enc = png::Encoder::new(&mut out, sz, sz);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                let mut w = enc.write_header().expect("png header");
                w.write_image_data(&straight).expect("png data");
            }
            straight.clear();
            out
        })
        .collect();
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (sz, img) in sizes.iter().zip(&images) {
        let dim = if *sz >= 256 { 0 } else { *sz as u8 };
        ico.extend_from_slice(&[dim, dim, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        ico.extend_from_slice(&img);
    }
    ico
}
