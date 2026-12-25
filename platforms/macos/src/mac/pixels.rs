//! Handing this app's pixel buffers to macOS, and the two things a capture needs before it's a
//! file or on the clipboard: its PNG marked with the display's density, and a thumbnail.

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_app_kit::{NSBitmapImageRep, NSImage};
use objc2_core_foundation::{CFData, CFRetained, CGSize};
use objc2_core_graphics::{CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo, CGBitmapInfo, kCGColorSpaceSRGB};
use prism_core::Image;
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

/// A `CGImage` holding a copy of `img`. `opaque` says the alpha bytes don't matter, which lets
/// macOS skip blending.
pub fn cg_image(img: &Image, opaque: bool) -> Option<CFRetained<CGImage>> {
    if img.w == 0 || img.h == 0 {
        return None;
    }
    let data = CFData::from_bytes(&img.data);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // B, G, R, A in memory is "alpha first" in a little-endian 32-bit word.
    let alpha = if opaque { CGImageAlphaInfo::NoneSkipFirst } else { CGImageAlphaInfo::PremultipliedFirst };
    let info = CGBitmapInfo(alpha.0 | objc2_core_graphics::CGImageByteOrderInfo::Order32Little.0);
    unsafe { CGImage::new(img.w as usize, img.h as usize, 8, 32, img.stride(), Some(&srgb), info, Some(&provider), std::ptr::null(), true, CGColorRenderingIntent::RenderingIntentDefault) }
}

/// An `NSImage` of `img` that's `img.w / scale` points wide, so it's sharp on a Retina display.
pub fn ns_image(img: &Image, scale: f32, opaque: bool) -> Option<Retained<NSImage>> {
    let cg = cg_image(img, opaque)?;
    let size = CGSize { width: (img.w as f32 / scale) as f64, height: (img.h as f32 / scale) as f64 };
    Some(NSImage::initWithCGImage_size(NSImage::alloc(), &cg, size))
}

/// The capture as a TIFF, which is what the Mac's clipboard has always carried pictures as and
/// every Mac app reads. It says how dense the display was, so a Retina capture pastes at the
/// size it had on the screen instead of twice that.
pub fn tiff(img: &Image, scale: f32) -> Option<Vec<u8>> {
    let cg = cg_image(img, true)?;
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &cg);
    rep.setSize(CGSize { width: (img.w as f32 / scale) as f64, height: (img.h as f32 / scale) as f64 });
    let data = rep.TIFFRepresentationUsingCompression_factor(objc2_app_kit::NSTIFFCompression::LZW, 0.0)?;
    Some(data.to_vec())
}

/// CRC-32 as PNG uses it.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Mark a PNG with the density of the display it was captured from, the way macOS marks its own
/// screenshots: 144 pixels an inch for a Retina display. Preview, Finder and the apps it's
/// pasted into then show it at the size it had on the screen. At scale 1, or if `png` isn't
/// one, it's returned as it was.
pub fn png_at_scale(png: Vec<u8>, scale: f32) -> Vec<u8> {
    // The signature, then the header chunk: 4 bytes of length, "IHDR", 13 of data, 4 of CRC.
    const HEADER_END: usize = 8 + 4 + 4 + 13 + 4;
    if scale <= 1.0 || png.len() < HEADER_END || &png[12..16] != b"IHDR" {
        return png;
    }
    let per_metre = (72.0 * scale as f64 / 0.0254).round() as u32;
    let mut chunk = Vec::with_capacity(21);
    chunk.extend_from_slice(b"pHYs");
    chunk.extend_from_slice(&per_metre.to_be_bytes());
    chunk.extend_from_slice(&per_metre.to_be_bytes());
    chunk.push(1); // the unit is the metre
    let mut out = Vec::with_capacity(png.len() + 21);
    out.extend_from_slice(&png[..HEADER_END]);
    out.extend_from_slice(&9u32.to_be_bytes());
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&crc32(&chunk).to_be_bytes());
    out.extend_from_slice(&png[HEADER_END..]);
    out
}

/// Average `factor`×`factor` blocks: a clean first step when shrinking a lot.
fn box_down(img: &Image, factor: u32) -> Image {
    if factor <= 1 {
        return img.clone();
    }
    let (w, h) = ((img.w / factor).max(1), (img.h / factor).max(1));
    let mut out = Image::new(w, h);
    let n = factor * factor;
    for y in 0..h {
        for x in 0..w {
            let mut s = [0u32; 4];
            for dy in 0..factor {
                let row = ((y * factor + dy).min(img.h - 1) * img.w) as usize;
                for dx in 0..factor {
                    let i = (row + (x * factor + dx).min(img.w - 1) as usize) * 4;
                    for (sum, value) in s.iter_mut().zip(&img.data[i..i + 4]) {
                        *sum += *value as u32;
                    }
                }
            }
            let o = ((y * w + x) * 4) as usize;
            for (pixel, sum) in out.data[o..o + 4].iter_mut().zip(s) {
                *pixel = (sum / n) as u8;
            }
        }
    }
    out
}

/// A thumbnail that fits in `max_w`×`max_h`.
pub fn thumbnail(img: &Image, max_w: u32, max_h: u32) -> Image {
    if img.w == 0 || img.h == 0 {
        return Image::new(1, 1);
    }
    let k = (max_w as f32 / img.w as f32).min(max_h as f32 / img.h as f32).min(1.0);
    let factor = ((1.0 / k) / 2.0).floor().max(1.0) as u32;
    let pre = box_down(img, factor);
    let (tw, th) = (((img.w as f32 * k).round() as u32).max(1), ((img.h as f32 * k).round() as u32).max(1));
    let Some(src) = Pixmap::from_vec(pre.data.clone(), tiny_skia::IntSize::from_wh(pre.w, pre.h).unwrap()) else { return pre };
    let Some(mut dst) = Pixmap::new(tw, th) else { return pre };
    let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..PixmapPaint::default() };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, Transform::from_scale(tw as f32 / pre.w as f32, th as f32 / pre.h as f32), None);
    Image::from_bgra(tw, th, dst.take()).unwrap_or(pre)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: u32, h: u32, bgra: [u8; 4]) -> Image {
        let mut img = Image::new(w, h);
        img.data.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&bgra));
        img
    }

    #[test]
    fn a_retina_png_says_how_dense_it_is() {
        let png = prism_core::image::encode_png(&flat(4, 2, [10, 20, 30, 255])).unwrap();
        assert_eq!(png_at_scale(png.clone(), 1.0), png, "an ordinary display needs no mark");
        let marked = png_at_scale(png.clone(), 2.0);
        assert_eq!(marked.len(), png.len() + 21);
        // Still a PNG that decodes to the same pixels, and it says 144 pixels an inch.
        let mut reader = png::Decoder::new(std::io::Cursor::new(&marked)).read_info().unwrap();
        let dims = reader.info().pixel_dims.unwrap();
        assert_eq!((dims.xppu, dims.yppu, dims.unit), (5669, 5669, png::Unit::Meter));
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..3], &[30, 20, 10]);
        assert_eq!(frame.buffer_size(), 4 * 2 * 3);
        assert_eq!(png_at_scale(b"not a png".to_vec(), 2.0), b"not a png");
    }

    #[test]
    fn a_thumbnail_fits_and_keeps_its_shape() {
        let t = thumbnail(&flat(3600, 2338, [200, 100, 50, 255]), 192, 116);
        assert!(t.w <= 192 && t.h <= 116 && (t.w == 192 || t.h == 116), "{}x{}", t.w, t.h);
        assert_eq!(t.rgb_at(5, 5), Some((50, 100, 200)));
        // Nothing is ever made bigger.
        let small = thumbnail(&flat(40, 20, [1, 2, 3, 255]), 192, 116);
        assert_eq!((small.w, small.h), (40, 20));
    }

    #[test]
    fn pixels_reach_macos_the_right_way_round() {
        let mut img = flat(2, 2, [0, 0, 255, 255]);
        img.data[..4].copy_from_slice(&[255, 0, 0, 255]); // top-left is blue, the rest red
        let cg = cg_image(&img, true).unwrap();
        let back = crate::mac::capture::image_from(&cg, 2, 2).unwrap();
        assert_eq!(back.data, img.data);
        let tiff = tiff(&img, 2.0).unwrap();
        assert!(tiff.starts_with(b"MM\0*") || tiff.starts_with(b"II*\0"));
        let rep = NSBitmapImageRep::imageRepWithData(&objc2_foundation::NSData::with_bytes(&tiff)).unwrap();
        assert_eq!((rep.pixelsWide(), rep.size().width), (2, 1.0), "two pixels, one point");
    }
}
