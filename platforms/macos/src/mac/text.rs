//! Text through Core Text: draw white on black into an 8-bit bitmap and use the brightness as
//! coverage. Core Text falls back to the system's fonts for scripts Geist lacks.
//!
//! The interface is the one the Windows host's `GdiText` has, which is what the capture overlay
//! draws its labels and the text tool with: [`CoreText::measure`], [`CoreText::mask`] and
//! `prism_core::render::TextRaster`.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSFont;
use objc2_core_foundation::{CFArray, CFAttributedString, CFData, CFRetained, kCFAllocatorNull};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext};
use objc2_core_text::{CTFont, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromData, CTFontSymbolicTraits, CTFontUIFontType, CTLine, CTRun};
use objc2_foundation::{NSAttributedString, NSDictionary, NSNumber, NSString};
use prism_core::render::{OnLight, TextMask, TextRaster};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

/// Geist, the interface typeface, built into the binary. Three real weights, each a file of
/// its own, as on Windows. See `assets/fonts/Geist-LICENSE.txt`.
const GEIST: [&[u8]; 3] = [
    include_bytes!("../../../../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../../../../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../../../../assets/fonts/Geist-SemiBold.ttf"),
];

/// A font read from memory. Core Text's descriptors can be used from any thread.
struct Loaded(CFRetained<CTFontDescriptor>);
unsafe impl Send for Loaded {}
unsafe impl Sync for Loaded {}

/// Geist's three weights, or `None` if any of them couldn't be read: all three or none, since a
/// missing one would quietly come out in another font.
///
/// Nothing is registered or installed. The fonts are handed to Core Text as bytes, and only
/// fonts made from these descriptors use them, so no other app, and nothing else in this one,
/// ever sees a "Geist" it didn't have before.
fn geist() -> Option<&'static [Loaded; 3]> {
    static FOUND: OnceLock<Option<[Loaded; 3]>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let load = |bytes: &'static [u8]| unsafe {
                // The bytes are part of the binary, so they're never copied or freed.
                let data = CFData::with_bytes_no_copy(None, bytes.as_ptr(), bytes.len() as isize, kCFAllocatorNull)?;
                let found: CFRetained<CFArray> = CTFontManagerCreateFontDescriptorsFromData(&data);
                let found: CFRetained<CFArray<CTFontDescriptor>> = CFRetained::cast_unchecked(found);
                found.get(0).map(Loaded)
            };
            Some([load(GEIST[0])?, load(GEIST[1])?, load(GEIST[2])?])
        })
        .as_ref()
}

/// Whether the interface is set in Geist. False only if it couldn't be loaded, and then
/// everything is in the system font.
#[cfg(test)]
pub fn has_geist() -> bool {
    geist().is_some()
}

/// Which of Geist's three weights stands for a weight from 100 to 900. 700 and up get SemiBold.
fn weight_class(weight: u32) -> usize {
    match weight {
        0..=449 => 0,
        450..=549 => 1,
        _ => 2,
    }
}

/// The weight `bold` has always meant here.
fn weight_of(bold: bool) -> u32 {
    if bold { 600 } else { 400 }
}

fn make_font(size: f64, weight: u32) -> CFRetained<CTFont> {
    let class = weight_class(weight);
    match geist() {
        Some(faces) => unsafe { CTFont::with_font_descriptor(&faces[class].0, size, std::ptr::null()) },
        None => {
            let kind = if class == 0 { CTFontUIFontType::System } else { CTFontUIFontType::EmphasizedSystem };
            unsafe { CTFont::new_ui_font_for_language(kind, size, None) }.expect("the system font")
        }
    }
}

/// Prism's typeface at `size` points, for AppKit's labels and controls: Geist, or the system
/// font if it couldn't be loaded. `weight` runs from 100 to 900.
pub fn ui_font(size: f64, weight: u32) -> Retained<NSFont> {
    let font = make_font(size, weight);
    // A CTFont is an NSFont under another name.
    unsafe { Retained::retain(CFRetained::as_ptr(&font).as_ptr() as *mut NSFont) }.expect("a font")
}

/// A piece of text as drawn: the words, their size in pixels, and their weight.
type Drawn = (String, u32, u32);

pub struct CoreText {
    fonts: RefCell<HashMap<(u32, usize), CFRetained<CTFont>>>,
    cache: RefCell<HashMap<Drawn, Rc<TextMask>>>,
    /// Sizes already measured: a page of text is measured many times a frame.
    sizes: RefCell<HashMap<Drawn, (i32, i32)>>,
}

impl Default for CoreText {
    fn default() -> Self {
        CoreText::new()
    }
}

impl CoreText {
    pub fn new() -> CoreText {
        CoreText { fonts: RefCell::new(HashMap::new()), cache: RefCell::new(HashMap::new()), sizes: RefCell::new(HashMap::new()) }
    }

    fn font(&self, px: u32, weight: u32) -> CFRetained<CTFont> {
        self.fonts.borrow_mut().entry((px, weight_class(weight))).or_insert_with(|| make_font(px as f64, weight)).clone()
    }

    /// The height of one line, and how far below its top the baseline sits.
    fn line_metrics(font: &CTFont) -> (i32, f64) {
        let (ascent, descent, leading) = unsafe { (font.ascent(), font.descent(), font.leading()) };
        ((ascent + descent + leading).ceil() as i32, ascent.round())
    }

    /// One laid-out line per line of `text`. A trailing newline still adds a line.
    fn lines(font: &CTFont, text: &str) -> Vec<CFRetained<CTLine>> {
        let font_object: &AnyObject = unsafe { &*(font as *const CTFont as *const AnyObject) };
        let yes = NSNumber::new_bool(true);
        // The colour comes from the context, so the same line could be drawn in any.
        let keys = [&*NSString::from_str("NSFont"), &*NSString::from_str("CTForegroundColorFromContext")];
        let attributes: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_slices(&keys, &[font_object, &**yes]);
        text.split('\n')
            .map(|line| {
                let string = unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(line), &attributes) };
                // An NSAttributedString is a CFAttributedString under another name.
                let string: &CFAttributedString = unsafe { &*(Retained::as_ptr(&string) as *const CFAttributedString) };
                unsafe { CTLine::with_attributed_string(string) }
            })
            .collect()
    }

    /// Whether any of `line` is in a font that brings its own colours, as emoji are.
    fn in_colour(line: &CTLine) -> bool {
        let runs = unsafe { line.glyph_runs() };
        (0..runs.count()).any(|i| {
            // The array holds CTRuns, and a run's "NSFont" is its CTFont: both live as long as `runs`.
            let run = unsafe { &*(runs.value_at_index(i) as *const CTRun) };
            let attributes = unsafe { run.attributes() };
            let attributes: &NSDictionary<NSString, AnyObject> = unsafe { &*(CFRetained::as_ptr(&attributes).as_ptr() as *const NSDictionary<NSString, AnyObject>) };
            attributes.objectForKey(&NSString::from_str("NSFont")).is_some_and(|font| {
                let font = unsafe { &*(Retained::as_ptr(&font) as *const CTFont) };
                unsafe { font.symbolic_traits() }.contains(CTFontSymbolicTraits::TraitColorGlyphs)
            })
        })
    }

    fn width(line: &CTLine) -> f64 {
        unsafe { line.typographic_bounds(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }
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
        let font = self.font(px, weight);
        let (line_h, _) = Self::line_metrics(&font);
        let lines = Self::lines(&font, text);
        let widest = lines.iter().map(|line| Self::width(line)).fold(0.0, f64::max);
        let size = (widest.ceil() as i32, line_h * lines.len() as i32);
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
        let font = self.font(px, weight);
        let lines = Self::lines(&font, text);
        let (line_h, baseline) = Self::line_metrics(&font);
        // macOS thickens text as it smooths it, and white text more than black. So it's drawn
        // both ways, white on black and black on white, and each is used where it belongs.
        let drawn = |ink: f64, behind: u8| -> Option<Vec<u8>> {
            let mut data = vec![behind; bw as usize * bh as usize];
            let gray = CGColorSpace::new_device_gray()?;
            // One byte a pixel and no alpha: what's drawn is the coverage itself, or its opposite.
            let context = unsafe { CGBitmapContextCreate(data.as_mut_ptr().cast(), bw as usize, bh as usize, 8, bw as usize, Some(&gray), 0) }?;
            CGContext::set_gray_fill_color(Some(&context), ink, 1.0);
            for (i, line) in lines.iter().enumerate() {
                // The context's y runs up from the bottom row; lines run down from the top.
                let from_top = i as f64 * line_h as f64 + baseline;
                CGContext::set_text_position(Some(&context), 1.0, bh as f64 - from_top);
                unsafe { line.draw(&context) };
            }
            drop(context);
            Some(data)
        };
        let data = drawn(1.0, 0)?;
        // Emoji keep their own colours whatever the ink, so drawn black on white they'd come out
        // as their own negative.
        if lines.iter().any(|line| Self::in_colour(line)) {
            return Some(TextMask { w: bw as u32, h: bh as u32, data, on_light: OnLight::Same });
        }
        let mut dark = drawn(0.0, 255)?;
        dark.iter_mut().for_each(|a| *a = 255 - *a);
        Some(TextMask { w: bw as u32, h: bh as u32, data, on_light: OnLight::Own(dark) })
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
}

impl prism_overlay::Text for CoreText {
    fn measure(&self, text: &str, px: f32, bold: bool) -> (i32, i32) {
        CoreText::measure(self, text, px, bold)
    }

    fn mask(&self, text: &str, px: f32, bold: bool) -> Option<Rc<TextMask>> {
        CoreText::mask(self, text, px, bold)
    }
}

impl TextRaster for CoreText {
    fn raster(&self, text: &str, px: f32, bold: bool) -> Option<TextMask> {
        self.mask(text, px, bold).map(|m| (*m).clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geist_is_built_in() {
        assert!(has_geist());
        let name = |weight| unsafe { make_font(14.0, weight).post_script_name() }.to_string();
        assert_eq!((name(400), name(500), name(600), name(700)), ("Geist-Regular".to_string(), "Geist-Medium".to_string(), "Geist-SemiBold".to_string(), "Geist-SemiBold".to_string()));
        assert_eq!(ui_font(13.0, 400).pointSize(), 13.0);
    }

    #[test]
    fn text_measures_by_its_lines() {
        let t = CoreText::new();
        let (w, h) = t.measure("Capture", 14.0, false);
        assert!((31..80).contains(&w) && (14..24).contains(&h), "{w}x{h}");
        // An empty string is one blank line, and a trailing newline is one more.
        assert_eq!(t.measure("", 14.0, false), (0, h));
        assert_eq!(t.measure("Capture\n", 14.0, false), (w, 2 * h));
        assert_eq!(t.measure("Capture\nthe screen", 14.0, false).1, 2 * h);
        assert!(t.measure("Capture", 14.0, true).0 > w, "bold is wider");
        assert!(t.measure("Capture", 28.0, false).0 > w * 3 / 2);
    }

    #[test]
    fn text_is_drawn_as_coverage() {
        let t = CoreText::new();
        let (w, h) = t.measure("Hi", 20.0, true);
        let m = t.raster("Hi", 20.0, true).unwrap();
        assert_eq!((m.w as i32, m.h as i32, m.data.len()), (w + 4, h + 2, ((w + 4) * (h + 2)) as usize));
        let ink: usize = m.data.iter().filter(|c| **c > 128).count();
        assert!(ink > 40 && ink < m.data.len() / 2, "{ink} of {}", m.data.len());
        // The top and bottom rows are clear, and so is the leftmost column: the letters sit
        // inside the box, the right way up.
        assert!(m.data[..m.w as usize].iter().all(|c| *c == 0));
        assert!(m.data.chunks_exact(m.w as usize).all(|row| row[0] == 0));
        // "H" has more ink in its top half than a descender-less baseline row below it would:
        // upside down, the empty descent would be at the top instead.
        let rows: Vec<usize> = m.data.chunks_exact(m.w as usize).map(|row| row.iter().filter(|c| **c > 128).count()).collect();
        let first = rows.iter().position(|n| *n > 0).unwrap();
        let last = rows.iter().rposition(|n| *n > 0).unwrap();
        assert!(first < rows.len() - 1 - last + 4, "more room below the letters (the descent) than above: {first} above, {} below", rows.len() - 1 - last);
        assert!(t.raster("", 20.0, false).is_none());
    }

    /// macOS thickens white text more than black, so dark text has lighter coverage of its own.
    #[test]
    fn dark_text_isnt_as_thick_as_white() {
        let m = CoreText::new().mask_weight("Get started", 13.0, 500).unwrap();
        let OnLight::Own(dark) = &m.on_light else { panic!("dark text has no coverage of its own") };
        assert_eq!(dark.len(), m.data.len());
        let ink = |data: &[u8]| data.iter().map(|a| *a as u32).sum::<u32>() / 255;
        let (white, black) = (ink(&m.data), ink(dark));
        assert!(black > white / 2 && black <= white, "{black} for dark text, {white} for white");
        // Kanji, from a fallback font, are text like any other. Emoji have colours of their own.
        let own = |text| matches!(CoreText::new().mask_weight(text, 20.0, 400).unwrap().on_light, OnLight::Own(_));
        assert!(own("\u{65E5}\u{672C}"));
        assert!(!own("\u{1F600}") && !own("Nice \u{1F600}"));
    }

    #[test]
    fn other_scripts_fall_back_to_a_system_font() {
        let t = CoreText::new();
        let m = t.raster("\u{65E5}\u{672C}\u{8A9E}", 20.0, false).unwrap();
        assert!(m.data.iter().filter(|c| **c > 128).count() > 30, "Geist has no kanji, and they're drawn all the same");
    }
}
