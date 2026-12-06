//! The capture overlay's window: the Linux host for `prism-overlay`.

use super::app::Ended;
use super::text::PangoText;
use super::{capture, look};
use prism_core::{IRect, Image};
use prism_overlay::{Mods, Options, Setup, Timer};

type Overlay = prism_overlay::Overlay<Window>;

/// What an overlay asks of the window it's shown in.
pub struct Window {
    /// How much bigger than 96 dots an inch the interface is drawn on this monitor.
    scale: f32,
}

impl prism_overlay::Host for Window {
    type Text = PangoText;
    type Back = Vec<u8>;

    fn shown(&self) -> bool {
        false
    }

    fn scale_at(&self, _x: i32, _y: i32) -> f32 {
        self.scale
    }

    fn mods(&self) -> Mods {
        Mods::default()
    }

    fn invalidate(&self, _dirty: IRect) {}

    fn present(&self, _back: &Vec<u8>, _dirty: IRect) -> bool {
        false
    }

    fn start_timer(&self, _timer: Timer, _ms: u32) {}
    fn stop_timer(&self, _timer: Timer) {}

    fn request_frame(&self) -> bool {
        false
    }

    fn grab_screen(&self, _with_pointer: bool) -> Option<Image> {
        None
    }

    fn grab_around(&self, _area: IRect) -> Option<Image> {
        None
    }

    fn ask_where_to_save(&self) {}
}

pub fn is_open() -> bool {
    false
}

pub fn live_unavailable() -> Option<&'static str> {
    Some("not yet")
}

pub fn open(_opts: Options, _token: Option<String>, ended: impl FnOnce(Ended) + Send + 'static) {
    ended(Ended::CouldNotCapture);
}

pub fn close() {}

/// An overlay over the picture `base` that no window shows: for pictures of it.
fn offscreen(base: Image, scale: f32, windows: Vec<IRect>) -> Overlay {
    let (w, h) = (base.w, base.h);
    let setup = Setup {
        host: Window { scale },
        text: PangoText::new(),
        back: vec![0u8; w as usize * h as usize * 4],
        origin: (0, 0),
        size: (w, h),
        base: Some(base),
        monitors: vec![IRect::new(0, 0, w as i32, h as i32)],
        windows,
        mouse: (w as i32 / 3, h as i32 / 3),
    };
    Overlay::offscreen(setup, look::accent(Default::default(), true))
}

/// The picture the scripted overlay is drawn over, and the scale to draw at: the first monitor
/// as it is now. With `PRISM_SELFTEST_BASE` naming a file, the picture is read from it instead:
/// a PNG, or the raw form the Windows app keeps (width and height as two little-endian 32-bit
/// numbers, then the BGRA pixels), so that two systems can draw over the very same picture.
/// `PRISM_SELFTEST_SCALE` sets the scale by hand.
fn selftest_base() -> Option<(Image, f32)> {
    let by_hand = std::env::var("PRISM_SELFTEST_SCALE").ok().and_then(|s| s.parse::<f32>().ok());
    if let Some(path) = std::env::var_os("PRISM_SELFTEST_BASE") {
        let kept = std::fs::read(&path).ok()?;
        let base = if kept.starts_with(b"\x89PNG") {
            capture::decode_png(&kept).ok()?
        } else if kept.len() >= 8 {
            let size = |at: usize| u32::from_le_bytes([kept[at], kept[at + 1], kept[at + 2], kept[at + 3]]);
            Image::from_bgra(size(0), size(4), kept[8..].to_vec())?
        } else {
            return None;
        };
        let scale = by_hand.or_else(|| capture::monitors().first().map(|m| m.scale)).unwrap_or(1.0);
        return Some((base, scale));
    }
    let (monitor, base) = capture::grab_monitors(false)?.into_iter().next()?;
    Some((base, by_hand.unwrap_or(monitor.scale)))
}

/// Render the overlay offscreen in a scripted state and return the frame. Used by
/// `--selftest-render` to check the look without taking over the screen. The scripts are
/// `prism_overlay`'s (see `Overlay::scene`).
pub fn render_offscreen(script: &str) -> Option<Image> {
    let (base, scale) = selftest_base()?;
    let (w, h) = (base.w, base.h);
    let mut ov = offscreen(base, scale, Vec::new());
    ov.scene(script);
    let composing = std::time::Instant::now();
    ov.compose_all();
    // How long a whole-screen frame takes to draw, for checking paint cost.
    if let Some(path) = std::env::var_os("PRISM_COMPOSE_LOG") {
        let _ = std::fs::write(path, format!("compose {:?}\n", composing.elapsed()));
    }
    let mut data = ov.back()?.clone();
    if ov.is_live() {
        // What the compositor would show: the premultiplied frame over the screen.
        for (d, s) in data.chunks_exact_mut(4).zip(ov.screen().data.chunks_exact(4)) {
            let inv = 255 - d[3] as u32;
            for c in 0..3 {
                d[c] = (d[c] as u32 + s[c] as u32 * inv / 255).min(255) as u8;
            }
            d[3] = 255;
        }
    }
    Image::from_bgra(w, h, data)
}
