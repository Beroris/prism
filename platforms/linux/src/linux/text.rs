//! Text through Pango, drawn with Cairo into a mask of how much of each pixel it covers. Pango
//! shapes every script and falls back to other fonts for what Geist lacks, as fontconfig says.
//!
//! Geist, the interface typeface, is built into the program and handed to fontconfig for this
//! process only: nothing is installed. If that fails, the desktop's own interface font is used.

use prism_core::render::{TextMask, TextRaster};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Geist, built into the program. Three real weights cut from `GeistVariable.ttf`, scaled up
/// 3% so the face sits as large as Inter did. See `assets/fonts/Geist-LICENSE.txt`.
const GEIST: [&[u8]; 3] = [
    include_bytes!("../../../../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../../../../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../../../../assets/fonts/Geist-SemiBold.ttf"),
];
const GEIST_FACE: &str = "Geist";
/// What fontconfig calls the desktop's interface font.
const SYSTEM_FACE: &str = "system-ui";

#[link(name = "fontconfig")]
unsafe extern "C" {
    /// Adds a font file to the fonts this process can use. A null config is the current one.
    fn FcConfigAppFontAddFile(config: *mut std::ffi::c_void, file: *const std::ffi::c_char) -> std::ffi::c_int;
}

/// Makes Geist available to this process only: nothing is installed on the system. Each font
/// is put in a file that exists only in memory and has no name on any disk, and fontconfig is
/// pointed at it. The files stay open for as long as Prism runs, since fonts are read lazily.
fn load_geist() -> bool {
    use std::io::Write;
    GEIST.iter().all(|data| {
        let Ok(fd) = rustix::fs::memfd_create("prism-font", rustix::fs::MemfdFlags::CLOEXEC) else { return false };
        let mut file = std::fs::File::from(fd);
        if file.write_all(data).is_err() {
            return false;
        }
        use std::os::fd::AsRawFd;
        let Ok(path) = std::ffi::CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())) else { return false };
        // SAFETY: the path is a C string that outlives the call, and a null config means the
        // process's current one, which fontconfig makes if there isn't one yet.
        let added = unsafe { FcConfigAppFontAddFile(std::ptr::null_mut(), path.as_ptr()) } != 0;
        // Kept open: closing it would take the font away from under fontconfig.
        std::mem::forget(file);
        added
    })
}

/// Prism's typeface: Geist, or if it couldn't be loaded, the desktop's interface font. Call it
/// before anything else draws text, GTK included: fonts added later aren't seen by a font map
/// that's already in use.
pub fn ui_face() -> &'static str {
    static FOUND: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FOUND.get_or_init(|| if load_geist() { GEIST_FACE } else { SYSTEM_FACE })
}

/// A piece of text as drawn: the words, their size in pixels, and their weight.
type Drawn = (String, u32, u32);

pub struct PangoText {
    context: pango::Context,
    face: &'static str,
    cache: RefCell<HashMap<Drawn, Rc<TextMask>>>,
    /// Sizes already measured: a page of text is measured many times a frame.
    sizes: RefCell<HashMap<Drawn, (i32, i32)>>,
}

/// The weight `bold` has always meant here.
fn weight_of(bold: bool) -> u32 {
    if bold { 600 } else { 400 }
}

/// The weight to ask for. Geist comes in three, and 700 and up get SemiBold too, so nothing is
/// emboldened by smearing an outline wider.
fn weight_for(face: &str, weight: u32) -> u32 {
    if face != GEIST_FACE {
        return weight;
    }
    match weight {
        0..=449 => 400,
        450..=549 => 500,
        _ => 600,
    }
}

impl PangoText {
    pub fn new() -> PangoText {
        PangoText::with_face(ui_face())
    }

    pub fn with_face(face: &'static str) -> PangoText {
        use pango::prelude::*;
        let context = pangocairo::FontMap::default().create_context();
        // Sizes are given in pixels, so the resolution only has to be the one that makes a
        // point a pixel's worth: 96.
        pangocairo::functions::context_set_resolution(&context, 96.0);
        // Greyscale, since the mask is one value a pixel, and letters on whole pixels: the
        // overlay places text at whole pixels and it has to stay sharp there.
        if let Ok(mut options) = cairo::FontOptions::new() {
            options.set_antialias(cairo::Antialias::Gray);
            options.set_hint_style(cairo::HintStyle::Slight);
            options.set_hint_metrics(cairo::HintMetrics::On);
            pangocairo::functions::context_set_font_options(&context, Some(&options));
        }
        PangoText { context, face, cache: RefCell::new(HashMap::new()), sizes: RefCell::new(HashMap::new()) }
    }

    fn layout(&self, text: &str, px: u32, weight: u32) -> pango::Layout {
        let mut font = pango::FontDescription::new();
        font.set_family(self.face);
        font.set_absolute_size(px as f64 * pango::SCALE as f64);
        font.set_weight(match weight_for(self.face, weight) {
            400 => pango::Weight::Normal,
            500 => pango::Weight::Medium,
            600 => pango::Weight::Semibold,
            other => pango::Weight::__Unknown(other as i32),
        });
        let layout = pango::Layout::new(&self.context);
        layout.set_font_description(Some(&font));
        layout.set_text(text);
        layout
    }

    /// Width and height of `text` in pixels. An empty string measures as one blank line.
    pub fn measure(&self, text: &str, px: f32, bold: bool) -> (i32, i32) {
        self.measure_weight(text, px, weight_of(bold))
    }

    /// `measure` at a weight from 100 to 900.
    pub fn measure_weight(&self, text: &str, px: f32, weight: u32) -> (i32, i32) {
        let px = px.round().max(6.0) as u32;
        let key = (text.to_string(), px, weight);
        if let Some(size) = self.sizes.borrow().get(&key) {
            return *size;
        }
        // Pango gives no text one line's height and a trailing newline a line of its own.
        let (w, h) = self.layout(text, px, weight).pixel_size();
        let size = if text.is_empty() { (0, h) } else { (w, h) };
        let mut sizes = self.sizes.borrow_mut();
        if sizes.len() > 4096 {
            sizes.clear();
        }
        sizes.insert(key, size);
        size
    }

    fn render(&self, text: &str, px: u32, weight: u32) -> Option<TextMask> {
        let (w, h) = self.measure_weight(text, px as f32, weight);
        if w <= 0 || h <= 0 {
            return None;
        }
        // A little slack: italic overhangs and antialiasing can spill a pixel past the box.
        let (bw, bh) = (w + 4, h + 2);
        let mut surface = cairo::ImageSurface::create(cairo::Format::A8, bw, bh).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            cr.move_to(1.0, 0.0);
            pangocairo::functions::show_layout(&cr, &self.layout(text, px, weight));
        }
        surface.flush();
        let stride = surface.stride() as usize;
        let rows = surface.data().ok()?;
        let mut data = Vec::with_capacity((bw * bh) as usize);
        for row in rows.chunks(stride).take(bh as usize) {
            data.extend_from_slice(&row[..bw as usize]);
        }
        Some(TextMask { w: bw as u32, h: bh as u32, data })
    }

    /// Cached render, for labels redrawn every frame.
    pub fn mask(&self, text: &str, px: f32, bold: bool) -> Option<Rc<TextMask>> {
        self.mask_weight(text, px, weight_of(bold))
    }

    /// `mask` at a weight from 100 to 900.
    pub fn mask_weight(&self, text: &str, px: f32, weight: u32) -> Option<Rc<TextMask>> {
        let px = px.round().max(6.0) as u32;
        let key = (text.to_string(), px, weight);
        if let Some(m) = self.cache.borrow().get(&key) {
            return Some(m.clone());
        }
        let m = Rc::new(self.render(text, px, weight)?);
        let mut cache = self.cache.borrow_mut();
        if cache.len() > 1024 {
            cache.clear();
        }
        cache.insert(key, m.clone());
        Some(m)
    }

    /// The family Pango really draws `self.face` with, for checking that Geist was found.
    #[cfg(test)]
    pub fn resolved_family(&self, weight: u32) -> Option<String> {
        use pango::prelude::*;
        let layout = self.layout("Prism", 16, weight);
        let font = layout.context().load_font(&layout.font_description()?)?;
        Some(font.describe().to_string())
    }
}

impl prism_overlay::Text for PangoText {
    fn measure(&self, text: &str, px: f32, bold: bool) -> (i32, i32) {
        PangoText::measure(self, text, px, bold)
    }

    fn mask(&self, text: &str, px: f32, bold: bool) -> Option<Rc<TextMask>> {
        PangoText::mask(self, text, px, bold)
    }
}

impl TextRaster for PangoText {
    fn raster(&self, text: &str, px: f32, bold: bool) -> Option<TextMask> {
        self.mask(text, px, bold).map(|m| TextMask { w: m.w, h: m.h, data: m.data.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geist_is_found_in_all_three_weights() {
        let text = PangoText::new();
        assert_eq!(text.face, GEIST_FACE, "the fonts built into the program couldn't be loaded");
        for (weight, name) in [(400, "Geist"), (500, "Medium"), (600, "Semi")] {
            let found = text.resolved_family(weight).unwrap_or_default();
            assert!(found.contains("Geist") && found.contains(name), "weight {weight} drew with {found}");
        }
    }

    #[test]
    fn no_text_is_one_line_high_and_a_newline_adds_a_line() {
        let text = PangoText::new();
        let (w, one) = text.measure("", 16.0, false);
        assert_eq!(w, 0);
        assert!(one >= 16, "{one}");
        let (w, h) = text.measure("Prism", 16.0, false);
        assert!(w > 20 && h == one, "{w}x{h}");
        assert_eq!(text.measure("Prism\n", 16.0, false).1, 2 * one);
        assert_eq!(text.measure("a\nb", 16.0, false).1, 2 * one);
        assert!(text.measure("Prism", 16.0, true).0 > w, "bold is wider");
    }

    #[test]
    fn text_is_drawn_into_its_mask() {
        let text = PangoText::new();
        let (w, h) = text.measure("Hg", 24.0, false);
        let mask = text.mask("Hg", 24.0, false).unwrap();
        assert_eq!((mask.w as i32, mask.h as i32), (w + 4, h + 2));
        assert_eq!(mask.data.len(), (mask.w * mask.h) as usize);
        assert!(mask.data.contains(&255), "solid ink somewhere");
        assert!(mask.data.iter().filter(|v| **v == 0).count() > mask.data.len() / 4, "and empty space around it");
        // Nothing to draw gives no mask, and the same text twice gives the same one.
        assert!(text.mask("", 24.0, false).is_none());
        assert!(Rc::ptr_eq(&mask, &text.mask("Hg", 24.0, false).unwrap()));
    }
}
