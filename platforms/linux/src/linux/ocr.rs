//! Reading text from a capture, with Tesseract when it's installed. Prism runs the `tesseract`
//! program and reads what it prints: nothing is linked in, so Prism starts and runs the same
//! without it, and says how to get it the first time text is wanted.
//!
//! Runs on a worker thread.

use prism_core::Image;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Screen text is often 11 to 14 px tall, which is below what Tesseract reads reliably. Small
/// captures are scaled up first; it costs a few milliseconds and fixes most misreads.
fn prepare(img: &Image, max_dim: u32) -> Image {
    let longest = img.w.max(img.h);
    let scale = if longest * 3 <= max_dim.min(2400) {
        3
    } else if longest * 2 <= max_dim.min(4000) {
        2
    } else {
        1
    };
    // A margin helps with text that touches the edge of the selection.
    let pad = 12 * scale;
    let (w, h) = (img.w * scale + 2 * pad, img.h * scale + 2 * pad);
    let mut out = Image::new(w, h);
    let sw = img.w as i64;
    let sh = img.h as i64;
    for y in 0..h {
        // Sample with bilinear filtering; padding clamps to the edge pixels.
        let fy = ((y as f32 - pad as f32 + 0.5) / scale as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as i64;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        for x in 0..w {
            let fx = ((x as f32 - pad as f32 + 0.5) / scale as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as i64;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;
            let px = |xx: i64, yy: i64, c: usize| img.data[((yy * sw + xx) * 4) as usize + c] as f32;
            let o = ((y * w + x) * 4) as usize;
            for c in 0..3 {
                let top = px(x0, y0, c) * (1.0 - tx) + px(x1, y0, c) * tx;
                let bot = px(x0, y1, c) * (1.0 - tx) + px(x1, y1, c) * tx;
                out.data[o + c] = (top * (1.0 - ty) + bot * ty).round() as u8;
            }
            out.data[o + 3] = 255;
        }
    }
    out
}

/// The picture as a PPM file, which Tesseract reads without anything having to be compressed
/// and unpacked again on the way.
fn ppm(img: &Image) -> Vec<u8> {
    let mut out = format!("P6\n{} {}\n255\n", img.w, img.h).into_bytes();
    out.reserve(img.w as usize * img.h as usize * 3);
    for px in img.data.chunks_exact(4) {
        out.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    out
}

/// Where the `tesseract` program is, if it's installed. `PRISM_TESSERACT` names one by hand.
pub fn program() -> Option<PathBuf> {
    if let Some(named) = std::env::var_os("PRISM_TESSERACT").map(PathBuf::from) {
        return named.is_file().then_some(named);
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join("tesseract")).find(|candidate| candidate.is_file())
}

/// What to tell someone who wants text read and has no Tesseract: the command for their
/// distribution, as far as it's known.
pub fn how_to_install() -> String {
    let command = install_command(&super::session::distro_ids());
    match command {
        Some(command) => format!("Reading text needs Tesseract, which isn't installed. In a terminal: {command}"),
        None => "Reading text needs Tesseract, which isn't installed. Install the \u{201C}tesseract\u{201D} package with your package manager.".to_string(),
    }
}

fn install_command(distro: &[String]) -> Option<&'static str> {
    let is = |name: &str| distro.iter().any(|id| id == name);
    if is("debian") || is("ubuntu") {
        Some("sudo apt install tesseract-ocr")
    } else if is("fedora") || is("rhel") || is("centos") {
        Some("sudo dnf install tesseract")
    } else if is("arch") {
        Some("sudo pacman -S tesseract tesseract-data-eng")
    } else if is("suse") || is("opensuse") {
        Some("sudo zypper install tesseract-ocr")
    } else if is("alpine") {
        Some("sudo apk add tesseract-ocr tesseract-ocr-data-eng")
    } else {
        None
    }
}

/// Tesseract's name for the language of a locale such as "de_DE.UTF-8".
fn language_of(locale: &str) -> Option<&'static str> {
    let lower = locale.to_ascii_lowercase();
    let code = lower.split(['_', '.', '@', '-']).next().unwrap_or_default();
    Some(match code {
        "en" => "eng",
        "de" => "deu",
        "fr" => "fra",
        "es" => "spa",
        "it" => "ita",
        "pt" => "por",
        "nl" => "nld",
        "pl" => "pol",
        "ru" => "rus",
        "uk" => "ukr",
        "sv" => "swe",
        "da" => "dan",
        "nb" | "no" | "nn" => "nor",
        "fi" => "fin",
        "cs" => "ces",
        "sk" => "slk",
        "hu" => "hun",
        "ro" => "ron",
        "tr" => "tur",
        "el" => "ell",
        "ja" => "jpn",
        "ko" => "kor",
        "zh" if lower.contains("tw") || lower.contains("hk") || lower.contains("hant") => "chi_tra",
        "zh" => "chi_sim",
        "ar" => "ara",
        "he" => "heb",
        "hi" => "hin",
        _ => return None,
    })
}

/// Which of the installed languages to read with: the user's own if Tesseract has it, with
/// English beside it, since screens are full of English whatever the language.
fn languages(installed: &[String], locale: &str) -> String {
    let has = |lang: &str| installed.iter().any(|l| l == lang);
    let mut chosen: Vec<&str> = Vec::new();
    if let Some(own) = language_of(locale).filter(|own| has(own)) {
        chosen.push(own);
    }
    if has("eng") && !chosen.contains(&"eng") {
        chosen.push("eng");
    }
    if chosen.is_empty()
        && let Some(any) = installed.iter().find(|l| l.as_str() != "osd" && l.as_str() != "equ")
    {
        chosen.push(any);
    }
    chosen.join("+")
}

fn installed_languages(tesseract: &std::path::Path) -> Vec<String> {
    let Ok(out) = Command::new(tesseract).arg("--list-langs").stdin(Stdio::null()).output() else { return Vec::new() };
    // The first line is a heading: "List of available languages in ... (2):".
    String::from_utf8_lossy(&out.stdout).lines().skip(1).map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

/// What Tesseract printed, tidied: no form feed at the end, no trailing spaces, no empty lines.
fn tidy(printed: &str) -> String {
    printed.replace('\u{c}', "").lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

pub fn recognize(img: &Image) -> Result<String, String> {
    if img.w == 0 || img.h == 0 {
        return Ok(String::new());
    }
    let tesseract = program().ok_or_else(how_to_install)?;
    let installed = installed_languages(&tesseract);
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty())).unwrap_or_default();
    let langs = languages(&installed, &locale);
    if langs.is_empty() {
        return Err("Tesseract has no language installed. Install one, such as the \u{201C}tesseract-ocr-eng\u{201D} package.".to_string());
    }
    let prepared = prepare(img, 6000);
    // A small selection is one block of text. A big one may be a whole page, with columns.
    let layout = if img.w.max(img.h) <= 1400 { "6" } else { "3" };
    let mut child = Command::new(&tesseract)
        .args(["stdin", "stdout", "-l", &langs, "--psm", layout, "--dpi", "200"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Tesseract couldn't be started: {e}"))?;
    let picture = ppm(&prepared);
    // Written from a thread of its own: Tesseract may start printing before it has read it all.
    let writer = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&picture);
        })
    });
    let out = child.wait_with_output().map_err(|e| format!("Tesseract stopped: {e}"))?;
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let last = said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("it gave no reason");
        return Err(format!("Tesseract couldn't read it: {}", last.trim()));
    }
    Ok(tidy(&String::from_utf8_lossy(&out.stdout)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_scales_small_and_pads() {
        let mut img = Image::new(10, 5);
        img.data.fill(200);
        let p = prepare(&img, 10_000);
        assert_eq!((p.w, p.h), (10 * 3 + 72, 5 * 3 + 72));
        assert!(p.data.chunks_exact(4).all(|px| px == [200, 200, 200, 255]));
        let big = Image::new(3000, 100);
        let p = prepare(&big, 10_000);
        assert_eq!(p.w, 3000 + 24);
    }

    #[test]
    fn the_picture_goes_to_tesseract_as_plain_rgb() {
        let img = Image::from_bgra(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
        assert_eq!(ppm(&img), b"P6\n2 1\n255\n\x03\x02\x01\x06\x05\x04");
    }

    #[test]
    fn text_is_read_in_the_users_language_and_english() {
        let installed = |langs: &[&str]| langs.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        assert_eq!(languages(&installed(&["deu", "eng", "osd"]), "de_DE.UTF-8"), "deu+eng");
        assert_eq!(languages(&installed(&["eng", "osd"]), "de_DE.UTF-8"), "eng", "German isn't installed");
        assert_eq!(languages(&installed(&["eng"]), "en_GB.UTF-8"), "eng");
        assert_eq!(languages(&installed(&["chi_tra", "eng"]), "zh_TW.UTF-8"), "chi_tra+eng");
        assert_eq!(languages(&installed(&["fra", "osd"]), "C"), "fra", "whatever there is, if English isn't there");
        assert_eq!(languages(&installed(&["osd"]), "en_US"), "");
    }

    #[test]
    fn what_tesseract_prints_is_tidied() {
        assert_eq!(tidy("Hello  \n\n  world\n\u{c}"), "Hello\n  world");
        assert_eq!(tidy("\u{c}"), "");
    }

    #[test]
    fn someone_without_tesseract_is_told_how_to_get_it() {
        let ids = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(install_command(&ids(&["ubuntu", "debian"])), Some("sudo apt install tesseract-ocr"));
        assert_eq!(install_command(&ids(&["fedora"])), Some("sudo dnf install tesseract"));
        assert_eq!(install_command(&ids(&["opensuse-tumbleweed", "opensuse", "suse"])), Some("sudo zypper install tesseract-ocr"));
        assert_eq!(install_command(&ids(&["something-else"])), None);
    }
}
