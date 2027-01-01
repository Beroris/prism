//! What the tests here draw text with.

use crate::Text;
use prism_core::render::{OnLight, TextMask, TextRaster};
use std::rc::Rc;

/// Text as solid blocks, half as wide as they're high: enough to see whether text is where it
/// should be, with no font.
pub struct Blocks;

impl TextRaster for Blocks {
    fn raster(&self, text: &str, px: f32, bold: bool) -> Option<TextMask> {
        let (w, h) = self.measure(text, px, bold);
        (w > 0 && h > 0).then(|| TextMask { w: w as _, h: h as _, data: vec![0xFF; w as usize * h as usize], on_light: OnLight::Same })
    }
}

impl Text for Blocks {
    fn measure(&self, text: &str, px: f32, _: bool) -> (i32, i32) {
        let widest = text.split('\n').map(|line| line.chars().count()).max().unwrap_or(0);
        ((widest as f32 * px * 0.5) as i32, (text.split('\n').count() as f32 * px * 1.25) as i32)
    }

    fn mask(&self, text: &str, px: f32, bold: bool) -> Option<Rc<TextMask>> {
        self.raster(text, px, bold).map(Rc::new)
    }
}
