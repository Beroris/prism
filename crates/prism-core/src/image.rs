//! Pixel buffers and the operations on them.
//!
//! Every buffer in the app is **BGRA, 8 bits per channel, premultiplied, rows top-down with no
//! padding**. That is what a 32-bit GDI DIB holds, so captures need no conversion. Screen pixels
//! are opaque, which makes premultiplied and straight alpha the same for them. tiny-skia expects
//! RGBA but only ever treats the channels symmetrically, so the renderer swaps red and blue in
//! the colours it paints with, and PNG export swaps them back once.

use crate::geom::IRect;

#[derive(Clone, Debug)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

impl Image {
    pub fn new(w: u32, h: u32) -> Image {
        Image { w, h, data: vec![0; w as usize * h as usize * 4] }
    }
    pub fn from_bgra(w: u32, h: u32, data: Vec<u8>) -> Option<Image> {
        (data.len() == w as usize * h as usize * 4).then_some(Image { w, h, data })
    }
    pub fn bounds(&self) -> IRect {
        IRect::new(0, 0, self.w as i32, self.h as i32)
    }
    pub fn stride(&self) -> usize {
        self.w as usize * 4
    }
    /// The pixel at (x, y) as (r, g, b), or `None` outside the image.
    pub fn rgb_at(&self, x: i32, y: i32) -> Option<(u8, u8, u8)> {
        if !self.bounds().contains(x, y) {
            return None;
        }
        let i = (y as usize * self.w as usize + x as usize) * 4;
        Some((self.data[i + 2], self.data[i + 1], self.data[i]))
    }

    /// Copy of the part of the image inside `r`, clipped to the image.
    pub fn crop(&self, r: IRect) -> Image {
        let r = r.intersect(&self.bounds());
        let mut out = Image::new(r.w.max(0) as u32, r.h.max(0) as u32);
        let (from, row) = (self.stride(), out.stride());
        in_bands(&mut out.data, row, |first, band| {
            for (i, line) in band.chunks_exact_mut(row).enumerate() {
                let at = (r.y as usize + first + i) * from + r.x as usize * 4;
                line.copy_from_slice(&self.data[at..at + row]);
            }
        });
        out
    }

    /// An image of `w`×`h` BGRA pixels copied from `px`, which come from the screen: whatever
    /// is in their alpha is noise, and they're made opaque.
    pub fn from_screen(w: u32, h: u32, px: &[u8]) -> Option<Image> {
        let mut out = Image::new(w, h);
        if px.len() != out.data.len() {
            return None;
        }
        let row = out.stride();
        in_bands(&mut out.data, row, |first, band| {
            let from = &px[first * row..first * row + band.len()];
            for (to, from) in band.chunks_exact_mut(row).zip(from.chunks_exact(row)) {
                to.copy_from_slice(from);
                make_opaque(to);
            }
        });
        Some(out)
    }
}

/// Work on this many bytes or more is shared between threads. Less is over sooner than a thread
/// can be started.
const SHARE_FROM: usize = 4 << 20;
/// More threads than this don't help: the memory is what's slow by then.
const MOST_THREADS: usize = 4;

/// Run `work` over `px`, whose rows are `row` bytes, in bands of whole rows: several at a time
/// when there's a lot of it. `work` gets the number of its band's first row, and the band.
fn in_bands(px: &mut [u8], row: usize, work: impl Fn(usize, &mut [u8]) + Sync) {
    if px.is_empty() || row == 0 {
        return;
    }
    let rows = px.len() / row;
    let threads = if px.len() < SHARE_FROM { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get()).min(MOST_THREADS).min(rows) };
    if threads <= 1 {
        return work(0, px);
    }
    let each = rows.div_ceil(threads);
    // Each thread takes a band until there are none left. Where Windows can't start another
    // thread, those there are do its share.
    let bands = std::sync::Mutex::new(px.chunks_mut(each * row).enumerate());
    let run = || {
        loop {
            let next = bands.lock().unwrap().next();
            let Some((i, band)) = next else { return };
            work(i * each, band);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            let _ = std::thread::Builder::new().spawn_scoped(scope, run);
        }
        run();
    });
}

fn make_opaque(row: &mut [u8]) {
    for p in row.chunks_exact_mut(4) {
        p[3] = 255;
    }
}

/// Lay the pixels of `src` inside `r` over the same place in `dst`, an image just as wide, with
/// their colours multiplied by `keep / 256`. 256 lays them as they are. The pixels are opaque.
pub fn lay(src: &[u8], dst: &mut [u8], w: u32, r: IRect, keep: u16) {
    let stride = w as usize * 4;
    if stride == 0 {
        return;
    }
    let r = r.intersect(&IRect::new(0, 0, w as i32, (src.len().min(dst.len()) / stride) as i32));
    if r.is_empty() {
        return;
    }
    let (x, wide) = (r.x as usize * 4, r.w as usize * 4);
    let rows = r.y as usize * stride..r.bottom() as usize * stride;
    let work = |first: usize, band: &mut [u8]| {
        for (i, line) in band.chunks_exact_mut(stride).enumerate() {
            let at = (r.y as usize + first + i) * stride + x;
            let (to, from) = (&mut line[x..x + wide], &src[at..at + wide]);
            if keep >= 256 {
                to.copy_from_slice(from);
            } else {
                // Every byte alike, alpha too, and then the alpha put right: that way the
                // compiler does sixteen at once.
                for (d, s) in to.iter_mut().zip(from) {
                    *d = ((*s as u16 * keep) >> 8) as u8;
                }
                make_opaque(to);
            }
        }
    };
    // A narrow strip of a big image is little work, however many rows it crosses.
    if wide * r.h as usize >= SHARE_FROM { in_bands(&mut dst[rows], stride, work) } else { work(0, &mut dst[rows]) }
}

/// Copy the pixels of `src_rect` (in source coordinates, already inside the source) into `dst`
/// with its top-left at (dx, dy). Rows that fall outside `dst` are skipped.
pub fn copy_rect(src: &[u8], src_w: u32, src_rect: IRect, dst: &mut [u8], dst_w: u32, dx: i32, dy: i32) {
    if src_rect.is_empty() || src_w == 0 || dst_w == 0 {
        return;
    }
    let dst_h = (dst.len() / (dst_w as usize * 4)) as i32;
    let src_h = (src.len() / (src_w as usize * 4)) as i32;
    // Clip against both buffers so callers can pass rough rectangles.
    let mut r = src_rect.intersect(&IRect::new(0, 0, src_w as i32, src_h));
    let (mut dx, mut dy) = (dx + (r.x - src_rect.x), dy + (r.y - src_rect.y));
    if dx < 0 {
        r.x -= dx;
        r.w += dx;
        dx = 0;
    }
    if dy < 0 {
        r.y -= dy;
        r.h += dy;
        dy = 0;
    }
    r.w = r.w.min(dst_w as i32 - dx);
    r.h = r.h.min(dst_h - dy);
    if r.is_empty() {
        return;
    }
    let row = r.w as usize * 4;
    for i in 0..r.h as usize {
        let s = ((r.y as usize + i) * src_w as usize + r.x as usize) * 4;
        let d = ((dy as usize + i) * dst_w as usize + dx as usize) * 4;
        dst[d..d + row].copy_from_slice(&src[s..s + row]);
    }
}

/// Approximate Gaussian blur of the pixels inside `r`: three box blurs of the given radius.
/// Edge pixels are clamped, so the region does not darken at its border.
pub fn blur_region(px: &mut [u8], w: u32, h: u32, r: IRect, radius: u32) {
    let r = r.intersect(&IRect::new(0, 0, w as i32, h as i32));
    if r.is_empty() || radius == 0 {
        return;
    }
    let (rw, rh) = (r.w as usize, r.h as usize);
    let mut a = vec![0u8; rw * rh * 4];
    copy_rect(px, w, r, &mut a, rw as u32, 0, 0);
    let mut b = vec![0u8; a.len()];
    let mean = Mean::of(2 * radius + 1);
    for _ in 0..3 {
        blur_rows(&a, &mut b, rw, radius as usize, mean);
        blur_columns(&b, &mut a, rw, rh, radius as usize, mean);
    }
    copy_rect(&a, rw as u32, IRect::new(0, 0, rw as i32, rh as i32), px, w, r.x, r.y);
}

/// Division by the number of samples in a box, to the nearest: a multiplication where that
/// gives exactly the same answer, which is many times faster.
#[derive(Clone, Copy)]
struct Mean {
    n: u32,
    by: u32,
}

impl Mean {
    /// `n` up to 255 is exact for a sum of `n` bytes: the product stays inside 32 bits and is
    /// off by less than it would take to reach the next whole number.
    fn of(n: u32) -> Mean {
        Mean { n, by: if n <= 255 { (1 << 24) / n + 1 } else { 0 } }
    }
    #[inline(always)]
    fn get(self, sum: u32) -> u8 {
        let sum = sum + self.n / 2;
        (if self.by != 0 { (sum * self.by) >> 24 } else { sum / self.n }) as u8
    }
}

/// A sliding box blur along each row.
fn blur_rows(src: &[u8], dst: &mut [u8], w: usize, radius: usize, mean: Mean) {
    let row = w * 4;
    in_bands(dst, row, |first, band| {
        for (i, line) in band.chunks_exact_mut(row).enumerate() {
            let from = &src[(first + i) * row..(first + i + 1) * row];
            let at = |x: usize| -> [u32; 4] { std::array::from_fn(|c| from[x * 4 + c] as u32) };
            let mut sum = [0u32; 4];
            // The box centred on the first pixel, with the edge repeated past the end.
            for k in 0..=2 * radius {
                let p = at(k.saturating_sub(radius).min(w - 1));
                for c in 0..4 {
                    sum[c] += p[c];
                }
            }
            for (x, out) in line.chunks_exact_mut(4).enumerate() {
                let (gone, next) = (at(x.saturating_sub(radius)), at((x + radius + 1).min(w - 1)));
                for c in 0..4 {
                    out[c] = mean.get(sum[c]);
                    sum[c] = sum[c] + next[c] - gone[c];
                }
            }
        }
    });
}

/// A sliding box blur down each column. It goes a whole row at a time, with a running sum for
/// every column: stepping down one column at a time would miss the cache at every pixel.
fn blur_columns(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize, mean: Mean) {
    let row = w * 4;
    let line = |y: usize| &src[y * row..(y + 1) * row];
    in_bands(dst, row, |first, band| {
        let mut sums = vec![0u32; row];
        for k in 0..=2 * radius {
            for (sum, v) in sums.iter_mut().zip(line((first + k).saturating_sub(radius).min(h - 1))) {
                *sum += *v as u32;
            }
        }
        for (i, out) in band.chunks_exact_mut(row).enumerate() {
            let y = first + i;
            for (o, sum) in out.iter_mut().zip(&sums) {
                *o = mean.get(*sum);
            }
            let (gone, next) = (line(y.saturating_sub(radius)), line((y + radius + 1).min(h - 1)));
            for ((sum, next), gone) in sums.iter_mut().zip(next).zip(gone) {
                *sum = *sum + *next as u32 - *gone as u32;
            }
        }
    });
}

/// Replace each `block`×`block` cell inside `r` with its average colour. The cells are aligned
/// to the picture, whose top-left corner is at `-origin` in `px`, and not to `r`: overlapping
/// pixelate regions line up, and one drawn on part of the picture matches one drawn on it all.
pub fn pixelate_region(px: &mut [u8], w: u32, h: u32, r: IRect, block: u32, origin: (i32, i32)) {
    let r = r.intersect(&IRect::new(0, 0, w as i32, h as i32));
    if r.is_empty() || block < 2 {
        return;
    }
    let b = block as i32;
    let start = |at: i32, from: i32| (at + from).div_euclid(b) * b - from;
    let mut cy = start(r.y, origin.1);
    while cy < r.bottom() {
        let mut cx = start(r.x, origin.0);
        while cx < r.right() {
            let cell = IRect::new(cx, cy, b, b).intersect(&r);
            let mut sum = [0u32; 4];
            for y in cell.y..cell.bottom() {
                for x in cell.x..cell.right() {
                    let p = (y as usize * w as usize + x as usize) * 4;
                    for c in 0..4 {
                        sum[c] += px[p + c] as u32;
                    }
                }
            }
            let n = (cell.w * cell.h).max(1) as u32;
            let avg = [sum[0] / n, sum[1] / n, sum[2] / n, sum[3] / n];
            for y in cell.y..cell.bottom() {
                for x in cell.x..cell.right() {
                    let p = (y as usize * w as usize + x as usize) * 4;
                    for c in 0..4 {
                        px[p + c] = avg[c] as u8;
                    }
                }
            }
            cx += b;
        }
        cy += b;
    }
}

/// Encode as an 8-bit RGB PNG (screenshots are opaque, so alpha would only add size).
pub fn encode_png(img: &Image) -> Result<Vec<u8>, String> {
    let mut rgb = vec![0; img.w as usize * img.h as usize * 3];
    let (row, from) = (img.w as usize * 3, img.stride());
    in_bands(&mut rgb, row, |first, band| {
        for (to, p) in band.chunks_exact_mut(3).zip(img.data[first * from..].chunks_exact(4)) {
            to.copy_from_slice(&[p[2], p[1], p[0]]);
        }
    });
    let mut out = Vec::with_capacity(rgb.len() / 3);
    {
        let mut enc = png::Encoder::new(&mut out, img.w, img.h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut wr = enc.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(&rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                let i = ((y * w + x) * 4) as usize;
                img.data[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        img
    }

    #[test]
    fn crop_clips_to_image() {
        let img = checker(10, 10);
        let c = img.crop(IRect::new(8, 8, 5, 5));
        assert_eq!((c.w, c.h), (2, 2));
        assert_eq!(c.rgb_at(0, 0), img.rgb_at(8, 8));
    }

    #[test]
    fn copy_rect_clips_negative_destination() {
        let src = checker(4, 4);
        let mut dst = vec![7u8; 4 * 4 * 4];
        copy_rect(&src.data, 4, IRect::new(0, 0, 4, 4), &mut dst, 4, -2, -2);
        // Source (2, 2) lands on destination (0, 0); the rest stays untouched.
        assert_eq!(&dst[0..4], &src.data[(2 * 4 + 2) * 4..(2 * 4 + 2) * 4 + 4]);
        assert_eq!(&dst[(3 * 4 + 3) * 4..(3 * 4 + 3) * 4 + 4], &[7, 7, 7, 7]);
    }

    #[test]
    fn blur_flattens_checker_and_stays_inside() {
        let mut img = checker(40, 40);
        let before = img.clone();
        blur_region(&mut img.data, 40, 40, IRect::new(10, 10, 20, 20), 3);
        let (r, _, _) = img.rgb_at(20, 20).unwrap();
        assert!((110..=145).contains(&r), "centre should be near grey, got {r}");
        assert_eq!(img.rgb_at(5, 5), before.rgb_at(5, 5));
        assert_eq!(img.rgb_at(30, 30), before.rgb_at(30, 30));
    }

    #[test]
    fn blur_keeps_flat_colour() {
        let mut img = Image::new(16, 16);
        img.data.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[10, 200, 30, 255]));
        blur_region(&mut img.data, 16, 16, IRect::new(0, 0, 16, 16), 4);
        assert!(img.data.chunks_exact(4).all(|p| p == [10, 200, 30, 255]));
    }

    #[test]
    fn pixelate_averages_cells() {
        let mut img = checker(8, 8);
        pixelate_region(&mut img.data, 8, 8, IRect::new(0, 0, 8, 8), 4, (0, 0));
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(img.rgb_at(x, y), Some((127, 127, 127)));
            }
        }
    }

    #[test]
    fn png_has_signature_and_swaps_channels() {
        let mut img = Image::new(2, 1);
        img.data.copy_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        let png = encode_png(&img).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let dec = png::Decoder::new(std::io::Cursor::new(png));
        let mut rd = dec.read_info().unwrap();
        let mut buf = vec![0; rd.output_buffer_size().unwrap()];
        let info = rd.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..info.buffer_size()], &[3, 2, 1, 6, 5, 4]);
    }

    /// Pixels with no pattern to them, the same every run.
    fn noise(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        let mut seed = 0x2545_F491u32;
        for p in img.data.chunks_exact_mut(4) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            p.copy_from_slice(&[seed as u8, (seed >> 8) as u8, (seed >> 16) as u8, 255]);
        }
        img
    }

    #[test]
    fn laying_dims_the_colour_keeps_it_opaque_and_stays_inside() {
        let src = [200, 100, 50, 255].repeat(6);
        let mut dst = vec![0; 24];
        lay(&src, &mut dst, 3, IRect::new(1, 1, 9, 9), 128);
        assert_eq!(dst[..16], [0; 16]);
        assert_eq!(dst[16..], [100, 50, 25, 255, 100, 50, 25, 255]);
        lay(&src, &mut dst, 3, IRect::new(-5, 0, 6, 1), 256);
        assert_eq!(dst[..8], [200, 100, 50, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn work_shared_between_threads_comes_out_the_same() {
        // Big enough to be shared, and with a last band shorter than the others.
        let img = noise(1501, 1003);
        let copy = Image::from_screen(img.w, img.h, &img.data).unwrap();
        assert!(copy.data == img.data);
        let r = IRect::new(3, 5, 1490, 990);
        let crop = img.crop(r);
        for (x, y) in [(0, 0), (1489, 989), (700, 251), (3, 744)] {
            assert_eq!(crop.rgb_at(x, y), img.rgb_at(x + r.x, y + r.y));
        }
        let mut laid = Image::new(img.w, img.h);
        lay(&img.data, &mut laid.data, img.w, r, 150);
        for y in 0..img.h as i32 {
            for x in 0..img.w as i32 {
                let want = if r.contains(x, y) { img.rgb_at(x, y).map(|(r, g, b)| [r, g, b].map(|v| (v as u32 * 150 / 256) as u8)).unwrap() } else { [0; 3] };
                assert_eq!(laid.rgb_at(x, y).map(|(r, g, b)| [r, g, b]).unwrap(), want, "{x}, {y}");
            }
        }
    }

    #[test]
    fn the_quick_mean_is_the_exact_one() {
        for n in (1..=301).step_by(2) {
            let mean = Mean::of(n);
            for sum in (0..=255 * n).step_by(if n < 40 { 1 } else { 7 }).chain([255 * n]) {
                assert_eq!(mean.get(sum) as u32, (sum + n / 2) / n, "{sum} / {n}");
            }
        }
    }

    /// The blur written the plain way, to hold the quick one to.
    fn plain_blur(img: &Image, radius: i32) -> Image {
        let mut a = img.clone();
        let win = 2 * radius as u32 + 1;
        for pass in 0..6 {
            let from = a.clone();
            for y in 0..img.h as i32 {
                for x in 0..img.w as i32 {
                    for c in 0..4 {
                        let sum: u32 = (-radius..=radius)
                            .map(|k| if pass % 2 == 0 { ((x + k).clamp(0, img.w as i32 - 1), y) } else { (x, (y + k).clamp(0, img.h as i32 - 1)) })
                            .map(|(x, y)| from.data[((y * img.w as i32 + x) * 4 + c) as usize] as u32)
                            .sum();
                        a.data[((y * img.w as i32 + x) * 4 + c) as usize] = ((sum + win / 2) / win) as u8;
                    }
                }
            }
        }
        a
    }

    #[test]
    fn blur_matches_the_plain_way_of_doing_it() {
        // One smaller than its own box, too.
        for (w, h, radius) in [(37, 23, 4), (9, 6, 12), (1, 5, 2)] {
            let img = noise(w, h);
            let mut quick = img.clone();
            blur_region(&mut quick.data, w, h, img.bounds(), radius);
            assert!(quick.data == plain_blur(&img, radius as i32).data, "{w}×{h}, radius {radius}");
        }
    }

    #[test]
    fn pixelating_part_of_a_picture_matches_pixelating_all_of_it() {
        let img = noise(60, 50);
        let r = IRect::new(14, 11, 30, 25);
        let mut whole = img.clone();
        pixelate_region(&mut whole.data, 60, 50, r, 8, (0, 0));
        let part = IRect::new(10, 7, 45, 40);
        let mut cut = img.crop(part);
        pixelate_region(&mut cut.data, 45, 40, r.offset(-part.x, -part.y), 8, (part.x, part.y));
        assert!(cut.data == whole.crop(part).data);
    }
}
