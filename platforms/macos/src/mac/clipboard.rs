//! Putting images and text on the clipboard.
//!
//! Images go on as PNG, which browsers, chat apps and editors prefer because it's lossless and
//! exact, and as TIFF, which is what the Mac clipboard has always carried and every Mac app
//! reads. Both say how dense the display was, so a Retina capture pastes at the size it had on
//! the screen.

use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF};
use objc2_foundation::{NSData, NSString};

/// Put an image on the clipboard: its PNG, its TIFF, or both. Each is optional so that a
/// caller whose encoding failed for one can still copy the other.
pub fn set_image(png: Option<&[u8]>, tiff: Option<&[u8]>) -> bool {
    if png.is_none() && tiff.is_none() {
        return false;
    }
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    let mut ok = false;
    unsafe {
        if let Some(png) = png {
            ok |= board.setData_forType(Some(&NSData::with_bytes(png)), NSPasteboardTypePNG);
        }
        if let Some(tiff) = tiff {
            ok |= board.setData_forType(Some(&NSData::with_bytes(tiff)), NSPasteboardTypeTIFF);
        }
    }
    ok
}

pub fn set_text(text: &str) -> bool {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    unsafe { board.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) }
}
