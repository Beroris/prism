//! Times the slow work on a picture of a 4K screen:
//! `cargo run --release -p prism-core --example timings`.
//! It only uses what every version has, so it can be built on an older one to compare.
use prism_core::{IRect, Image, image};
use std::time::Instant;

/// Something like a screen: flat areas, lines of text, and a picture with noise in it.
fn screen(w: u32, h: u32) -> Image {
    let mut img = Image::new(w, h);
    let mut seed = 0x2545_F491u32;
    for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let v = if x > w / 2 && y > h / 2 {
            [(x / 16) as u8, (y / 16) as u8, (seed & 15) as u8 + 90]
        } else if y % 24 < 12 && (x / 7 + y / 24 * 13) % 5 < 3 && (seed & 3) != 0 {
            [40, 40, 40]
        } else {
            [244, 244, 244]
        };
        p.copy_from_slice(&[v[0], v[1], v[2], 255]);
    }
    img
}

fn time(name: &str, mut work: impl FnMut()) {
    let mut took: Vec<f64> = (0..15)
        .map(|_| {
            let start = Instant::now();
            work();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    took.sort_by(f64::total_cmp);
    println!("{name}: median {:.2} ms, best {:.2}, worst {:.2}", took[7], took[0], took[14]);
}

fn main() {
    let (w, h) = (3840, 2160);
    let img = screen(w, h);
    println!("PNG {} bytes", image::encode_png(&img).unwrap().len());
    time("PNG of 4K", || drop(std::hint::black_box(image::encode_png(&img))));
    time("copy of 4K", || drop(std::hint::black_box(img.crop(img.bounds()))));
    let mut px = img.data.clone();
    time("blur 1200x800, radius 10", || image::blur_region(&mut px, w, h, IRect::new(1500, 700, 1200, 800), 10));
    time("blur 200x100, radius 10", || image::blur_region(&mut px, w, h, IRect::new(1500, 700, 200, 100), 10));
}
