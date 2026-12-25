//! A made-up screen and a clipboard of Prism's own, for trying the app on a Mac in use.
//!
//! With `PRISM_STAND_IN` set to a PNG, every capture is a piece of that picture and everything
//! copied goes to a clipboard no other app looks at. Nothing of what's really on the screen or
//! the clipboard is read or changed, so none of it needs the Screen Recording permission.

use objc2::rc::Retained;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::NSString;
use prism_core::{IRect, Image};
use std::sync::OnceLock;

/// The made-up screen, if there is one.
fn screen() -> Option<&'static Image> {
    static SCREEN: OnceLock<Option<Image>> = OnceLock::new();
    SCREEN.get_or_init(|| std::fs::read(std::env::var_os("PRISM_STAND_IN")?).ok().as_deref().and_then(decode)).as_ref()
}

/// Whether the screen is a made-up one. Asking for one that can't be read counts too, so that
/// a mistyped path never turns into a capture of the real screen.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PRISM_STAND_IN").is_some())
}

/// `part` of a display, in its own pixels, out of the made-up screen. Black beyond its edges.
pub fn grab(part: IRect) -> Image {
    let mut out = Image::new(part.w as u32, part.h as u32);
    out.data.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    if let Some(screen) = screen() {
        let there = part.intersect(&screen.bounds());
        if !there.is_empty() {
            prism_core::image::copy_rect(&screen.data, screen.w, there, &mut out.data, part.w as u32, there.x - part.x, there.y - part.y);
        }
    }
    out
}

/// The clipboard: everyone's, or with a made-up screen, Prism's own.
pub fn pasteboard() -> Retained<NSPasteboard> {
    if on() { NSPasteboard::pasteboardWithName(&NSString::from_str("Prism stand-in")) } else { NSPasteboard::generalPasteboard() }
}

/// A PNG as a picture.
pub fn decode(png: &[u8]) -> Option<Image> {
    let pixmap = tiny_skia::Pixmap::decode_png(png).ok()?;
    let data = pixmap.data().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    Image::from_bgra(pixmap.width(), pixmap.height(), data)
}
