//! Putting images and text on the clipboard.
//!
//! Images go on as both `CF_DIB` (every Windows app reads it; Windows derives `CF_BITMAP` and
//! `CF_DIBV5` from it) and the registered "PNG" format, which browsers, chat apps and Office
//! prefer because it's lossless and exact.

use crate::util::wide;
use prism_core::Image;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::core::PCWSTR;

/// Memory of the kind the clipboard takes. It's freed here unless the clipboard took it.
struct Block(HGLOBAL);

// Windows lets any thread use it: it's made on a worker and handed over on the main thread.
unsafe impl Send for Block {}

impl Block {
    /// `len` bytes, filled in by `fill`, which must write all of them.
    fn new(len: usize, fill: impl FnOnce(&mut [u8])) -> Option<Block> {
        unsafe {
            // Zeroed, so that it's only ever read as bytes that were written.
            let block = Block(GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, len.max(1)).ok()?);
            let p = GlobalLock(block.0) as *mut u8;
            if p.is_null() {
                return None;
            }
            fill(std::slice::from_raw_parts_mut(p, len));
            let _ = GlobalUnlock(block.0);
            Some(block)
        }
    }

    fn of(bytes: &[u8]) -> Option<Block> {
        Block::new(bytes.len(), |to| to.copy_from_slice(bytes))
    }

    /// Hand it to the clipboard, which has to be open.
    fn give(self, format: u32) -> bool {
        let given = unsafe { SetClipboardData(format, Some(HANDLE(self.0.0))) }.is_ok();
        if given {
            // It's the clipboard's now.
            std::mem::forget(self);
        }
        given
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalFree(Some(self.0));
        }
    }
}

const HEADER: usize = std::mem::size_of::<BITMAPINFOHEADER>();

/// Write `img` into `out` as a packed bottom-up 32-bit DIB: header then pixels. Bottom-up is
/// what older readers expect.
fn write_dib(img: &Image, out: &mut [u8]) {
    let header = BITMAPINFOHEADER {
        biSize: HEADER as u32,
        biWidth: img.w as i32,
        biHeight: img.h as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: img.w * img.h * 4,
        ..Default::default()
    };
    let (head, pixels) = out.split_at_mut(HEADER);
    head.copy_from_slice(unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, HEADER) });
    let stride = img.stride();
    for (to, row) in pixels.chunks_exact_mut(stride).zip(img.data.chunks_exact(stride).rev()) {
        to.copy_from_slice(row);
    }
}

/// An image in the forms the clipboard takes it. Making it copies every pixel, so it's made on
/// a worker, and all that's left for the main thread is to hand it over.
pub struct Picture {
    dib: Block,
    png: Option<Block>,
}

impl Picture {
    pub fn new(img: &Image) -> Option<Picture> {
        Some(Picture { dib: Block::new(HEADER + img.data.len(), |out| write_dib(img, out))?, png: None })
    }

    /// With the same image as a PNG. Without one the DIB alone still works everywhere.
    pub fn with_png(mut self, png: &[u8]) -> Picture {
        self.png = Block::of(png);
        self
    }
}

/// Open the clipboard, retrying briefly: another app (often a clipboard manager reacting to the
/// last change) may hold it for a moment.
fn open(hwnd: HWND) -> bool {
    for attempt in 0..10 {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10 + attempt * 5));
    }
    false
}

/// Put an image on the clipboard.
pub fn set_image(hwnd: HWND, picture: Picture) -> bool {
    if !open(hwnd) {
        return false;
    }
    unsafe {
        let _ = EmptyClipboard();
        let ok = picture.dib.give(CF_DIB.0 as u32);
        if let Some(png) = picture.png {
            let name = wide("PNG");
            let format = RegisterClipboardFormatW(PCWSTR(name.as_ptr()));
            if format != 0 {
                png.give(format);
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

pub fn set_text(hwnd: HWND, text: &str) -> bool {
    // Windows line endings, so Notepad and friends keep the lines.
    let normalized = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let units: Vec<u16> = normalized.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(units.as_ptr() as *const u8, units.len() * 2) };
    let Some(block) = Block::of(bytes) else { return false };
    if !open(hwnd) {
        return false;
    }
    unsafe {
        let _ = EmptyClipboard();
        let ok = block.give(CF_UNICODETEXT.0 as u32);
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_is_bottom_up_with_header() {
        let mut img = Image::new(1, 2);
        img.data.copy_from_slice(&[1, 1, 1, 255, 2, 2, 2, 255]);
        let mut d = vec![0; HEADER + 8];
        write_dib(&img, &mut d);
        assert_eq!(&d[..4], &(HEADER as u32).to_le_bytes());
        assert_eq!(&d[HEADER..HEADER + 4], &[2, 2, 2, 255]);
        assert_eq!(&d[HEADER + 4..], &[1, 1, 1, 255]);
    }
}
