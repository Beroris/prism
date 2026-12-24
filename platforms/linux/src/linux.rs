//! Prism for Linux: one resident process with a tray icon and shortcuts, a capture overlay
//! drawn by `prism-overlay`, and Settings as a window of its own.

mod app;
mod autostart;
mod capture;
mod clipboard;
mod crash;
mod dbus;
mod hotkey;
mod ipc;
mod look;
mod notify;
mod ocr;
mod overlay;
mod portal;
mod session;
mod settings_ui;
mod surface;
mod text;
mod tray;
mod util;

use app::Command;
use std::time::Duration;

const USAGE: &str = "Prism: screenshots and annotation.

Usage: prism [COMMAND]

  --region        Choose a region to capture (the default once Prism is running)
  --screen        Capture the screen the pointer is on (on Wayland with several
                  monitors, the one you click)
  --text          Choose a region and copy its text
  --last          Capture the last region again
  --last-markup   Open the last region again, ready to mark up
  --settings      Open Settings
  --welcome       Show the welcome again
  --quit          Quit Prism
  --background    Start Prism without opening anything

The first start stays running, with an icon in the tray. Starting Prism again hands the
command to the copy that's running.";

pub fn main() {
    crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |name: &str| args.iter().position(|a| a == name).map(|i| &args[i + 1..]);

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{} {}", util::APP_NAME, env!("CARGO_PKG_VERSION"));
        return;
    }
    // Hidden switches, for building the package and for checking a build by hand.
    if let Some(rest) = after("--render-icon") {
        // --render-icon <size> <out.png> : Prism's icon, for the desktop entry.
        let size = rest.first().and_then(|s| s.parse().ok()).unwrap_or(256);
        let out = rest.get(1).cloned().unwrap_or_else(|| "prism.png".into());
        std::process::exit(render_icon(size, &out));
    }
    if let Some(rest) = after("--selftest-render") {
        // --selftest-render <script> <out.png> : draw the overlay off-screen in a scripted state.
        let script = rest.first().cloned().unwrap_or_else(|| "annotated".into());
        let out = rest.get(1).cloned().unwrap_or_else(|| "overlay.png".into());
        std::process::exit(selftest_render(&script, &out));
    }
    if let Some(rest) = after("--selftest-surface") {
        // --selftest-surface [ms] : a dimmed, frozen picture of every monitor, until Esc.
        std::process::exit(surface::selftest(rest.first().and_then(|s| s.parse().ok()).unwrap_or(10_000)));
    }
    if let Some(rest) = after("--selftest-clipboard") {
        // --selftest-clipboard <target> [out] : what the clipboard gives for "image/png",
        // "UTF8_STRING" or "TARGETS": how many bytes, and the bytes themselves into a file.
        let target = rest.first().cloned().unwrap_or_else(|| "TARGETS".into());
        let Some(bytes) = clipboard::read_back(&target) else {
            println!("nothing as {target}");
            std::process::exit(1);
        };
        println!("{} bytes as {target}", bytes.len());
        if let Some(out) = rest.get(1) {
            let _ = std::fs::write(out, &bytes);
        }
        return;
    }
    if args.iter().any(|a| a == "--settings-ui") {
        std::process::exit(settings_ui::run(settings_ui::Page::General));
    }
    if args.iter().any(|a| a == "--welcome-ui") {
        std::process::exit(settings_ui::run(settings_ui::Page::Welcome));
    }
    if args.iter().any(|a| a == "--allow-ui") {
        std::process::exit(settings_ui::run(settings_ui::Page::Allow));
    }
    if let Some(unknown) = args.iter().find(|a| a.as_str() != "--background" && Command::parse(a).is_none_or(|_| !a.starts_with("--"))) {
        eprintln!("prism: {unknown} isn't something Prism knows. Try --help.");
        std::process::exit(2);
    }

    let command = args.iter().find_map(|a| Command::parse(a));
    let background = args.iter().any(|a| a == "--background");
    // Leave to take the keyboard, from whoever started this: a launcher, or the desktop's own
    // shortcut. It's for this start only, and not for anything started from here.
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty());
    // SAFETY: nothing else is running yet, so nothing reads the environment while it changes.
    unsafe { std::env::remove_var("XDG_ACTIVATION_TOKEN") };

    // One instance. A second start forwards its command and exits.
    match ipc::claim() {
        ipc::Claim::Running(stream) => {
            if !background {
                let mut line = command.unwrap_or(Command::Region).as_str().to_string();
                if let Some(token) = &token {
                    line.push_str(&format!(" token={token}"));
                }
                if ipc::ask_on(stream, &line, Duration::from_secs(3)).is_none() {
                    eprintln!("prism: the copy that's running didn't answer.");
                    std::process::exit(1);
                }
            }
        }
        ipc::Claim::Failed(why) => {
            eprintln!("prism: {why}");
            std::process::exit(1);
        }
        ipc::Claim::First(listener, _lock) => {
            if command == Some(Command::Quit) {
                ipc::close();
                return;
            }
            app::start(listener, command, token, background);
        }
    }
}

fn render_icon(size: u32, out: &str) -> i32 {
    let size = size.clamp(8, 1024);
    let icon = prism_core::icon::render_rgba(size);
    // The icon has see-through corners, so it's written with its alpha, not as a capture is.
    let rgba: Vec<u8> = icon
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    let mut png = Vec::new();
    let written = (|| {
        let mut encoder = png::Encoder::new(&mut png, size, size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&rgba)
    })();
    if written.is_err() {
        return 3;
    }
    if std::fs::write(out, png).is_err() {
        return 4;
    }
    0
}

/// Render the overlay offscreen to a PNG, for checking the UI without taking over the screen.
fn selftest_render(script: &str, out: &str) -> i32 {
    let t = std::time::Instant::now();
    let Some(img) = overlay::render_offscreen(script) else { return 2 };
    let elapsed = t.elapsed();
    let Ok(png) = prism_core::image::encode_png(&img) else { return 3 };
    if std::fs::write(out, png).is_err() {
        return 4;
    }
    let _ = std::fs::write(format!("{out}.txt"), format!("render {:?}\n", elapsed));
    0
}
