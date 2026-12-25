//! Text recognition with Vision, the engine built into macOS. Nothing to download, and nothing
//! leaves the Mac.
//!
//! Runs on a worker thread; Vision is only loaded the first time someone grabs text.

use super::pixels;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSDictionary};
use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel};
use prism_core::Image;

pub fn recognize(img: &Image) -> Result<String, String> {
    if img.w == 0 || img.h == 0 {
        return Ok(String::new());
    }
    let image = pixels::cg_image(img, true).ok_or("The selection couldn't be read.")?;
    let request = VNRecognizeTextRequest::new();
    unsafe {
        // The slower of Vision's two ways, which is the one that reads small screen text well.
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setUsesLanguageCorrection(true);
        // Not just the system's language: whatever is on the screen.
        request.setAutomaticallyDetectsLanguage(true);
    }
    let handler = unsafe { VNImageRequestHandler::initWithCGImage_options(VNImageRequestHandler::alloc(), &image, &NSDictionary::new()) };
    let as_request: Retained<VNRequest> = Retained::into_super(Retained::into_super(request.clone()));
    handler.performRequests_error(&NSArray::from_retained_slice(&[as_request])).map_err(|e| e.localizedDescription().to_string())?;
    // Vision hands lines back top to bottom, each with its best guesses, best first.
    let mut lines = Vec::new();
    for found in request.results().iter().flatten() {
        if let Some(best) = found.topCandidates(1).firstObject() {
            lines.push(best.string().to_string());
        }
    }
    Ok(lines.join("\n"))
}

/// Get Vision ready ahead of the first real read, on a thread of its own. The first time ever
/// that a copy of Prism reads text, macOS builds its recognizer for it and keeps the result in
/// `~/Library/Caches`, under the app's name: 13 seconds was measured for that, against a
/// twentieth of a second from then on. Started when the text overlay opens, most of the wait is
/// over by the time a region has been chosen.
pub fn warm_up() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("ocr-warm-up".into()).spawn(|| {
            let mut blank = Image::new(64, 64);
            blank.data.fill(255);
            let _ = crate::mac::crash::guard(|| recognize(&blank));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use prism_core::render::TextRaster;

    #[test]
    fn text_drawn_on_a_picture_is_read_back() {
        // Dark text on white, as a screen has it: two lines, drawn with this app's own text.
        let text = crate::mac::text::CoreText::new();
        let mut img = Image::new(640, 160);
        img.data.fill(255);
        let mut pixmap = tiny_skia::PixmapMut::from_bytes(&mut img.data, 640, 160).unwrap();
        for (i, line) in ["Capture the screen", "Prism reads 42 words"].iter().enumerate() {
            let mask = text.raster(line, 32.0, false).unwrap();
            prism_core::render::blend_mask(&mut pixmap, 24, 24 + i as i32 * 56, &mask, prism_core::Rgba::BLACK);
        }
        let read = recognize(&img).unwrap();
        assert_eq!(read, "Capture the screen\nPrism reads 42 words");
        assert_eq!(recognize(&Image::new(0, 0)).unwrap(), "");
    }
}
