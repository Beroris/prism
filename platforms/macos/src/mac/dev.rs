//! Switches for building and checking Prism. None of them is for everyday use, and none shows
//! in the menu: `scripts/package-macos.sh` uses one, and the rest are for looking at what
//! Prism draws without taking over the screen.

use super::capture;
use super::surface::{self, Surface};

#[path = "drive.rs"]
mod drive;
use objc2::MainThreadMarker;
use prism_core::{IRect, Image};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

/// Run the switch in `args`, if there's one. Returns the exit code, or `None` to carry on as
/// the app.
pub fn run(mtm: MainThreadMarker, args: &[String]) -> Option<i32> {
    let after = |switch: &str| args.iter().position(|a| a == switch).map(|i| &args[i + 1..]);
    if let Some(rest) = after("--selftest-render") {
        // --selftest-render <script> <out.png> : the overlay in a scripted state, off screen.
        let script = rest.first().cloned().unwrap_or_default();
        let out = rest.get(1).cloned().unwrap_or_else(|| "overlay.png".into());
        return Some(selftest_render(&script, &out));
    }
    if let Some(rest) = after("--write-iconset") {
        // --write-iconset <folder> : the app icon at every size `iconutil` wants.
        return Some(write_iconset(Path::new(rest.first().map(String::as_str).unwrap_or("Prism.iconset"))));
    }
    if let Some(rest) = after("--selftest-window") {
        // --selftest-window <what> <out.png> : open one of Prism's windows and keep a picture of
        // it as the window server has it. `what` is settings-general, settings-shortcuts,
        // settings-capturing, settings-saving, welcome, permission or popup. `PRISM_DARK` shows
        // it in the dark appearance.
        let what = rest.first().cloned().unwrap_or_default();
        let out = rest.get(1).cloned().unwrap_or_else(|| "window.png".into());
        return Some(selftest_window(mtm, &what, &out));
    }
    if let Some(rest) = after("--selftest-drive") {
        // --selftest-drive <folder> : a whole capture, driven by events handed to Prism's own
        // windows, with pictures of each step kept in `folder`. Nothing is sent to any other
        // app, and the clipboard is put back as it was.
        return Some(drive::run(mtm, Path::new(rest.first().map(String::as_str).unwrap_or("drive"))));
    }
    if let Some(rest) = after("--selftest-ocr") {
        // --selftest-ocr <picture.png> : what Vision reads in a picture, and how long it takes.
        let Some(img) = rest.first().and_then(|path| std::fs::read(path).ok()).and_then(|png| super::standin::decode(&png)) else { return Some(2) };
        // Twice: the first time includes Vision loading itself.
        for _ in 0..2 {
            let started = std::time::Instant::now();
            let read = super::ocr::recognize(&img);
            println!("{:?}\n{}", started.elapsed(), read.unwrap_or_else(|e| format!("ERROR {e}")));
        }
        return Some(0);
    }
    if args.iter().any(|a| a == "--selftest-crash") {
        // --selftest-crash : panic on purpose, inside a guard as everything AppKit calls is, and
        // check the note it leaves beside the settings.
        let caught = super::crash::guard(|| -> u32 { panic!("a crash made on purpose, to check the note") });
        let note = std::fs::read_to_string(super::crash::file()).unwrap_or_default();
        let ok = caught.is_none() && note.contains("a crash made on purpose") && note.contains(env!("CARGO_PKG_VERSION")) && note.contains("dev.rs");
        println!("{}{note}", if ok { "ok   a panic is caught and written down:\n" } else { "FAIL\n" });
        return Some(if ok { 0 } else { 1 });
    }
    if args.iter().any(|a| a == "--login-item") {
        // --login-item : whether this copy starts at login, as macOS has it.
        println!("{:?}", super::system::autostart());
        return Some(0);
    }
    if args.iter().any(|a| a == "--selftest-settings") {
        // --selftest-settings : open Settings, use its controls, and check that each change
        // reaches the settings file, that a new shortcut is registered, and that a change made
        // to the file from outside is picked up.
        return Some(selftest_settings(mtm));
    }
    if let Some(rest) = after("--surface-demo") {
        // --surface-demo [seconds] : a dimmed frozen screenshot on every display. Esc closes it,
        // or it closes by itself after `seconds`.
        return Some(surface_demo(mtm, rest.first().and_then(|s| s.parse().ok())));
    }
    None
}

pub fn write_png(img: &Image, out: &Path) -> bool {
    prism_core::image::encode_png(img).is_ok_and(|png| std::fs::write(out, png).is_ok())
}

/// Render the overlay offscreen to a PNG, for checking the look without taking over the screen.
fn selftest_render(script: &str, out: &str) -> i32 {
    let started = std::time::Instant::now();
    let Some(img) = super::overlay::render_offscreen(script) else { return 2 };
    let elapsed = started.elapsed();
    if !write_png(&img, Path::new(out)) {
        return 3;
    }
    let _ = std::fs::write(format!("{out}.txt"), format!("render {elapsed:?}\n"));
    0
}

/// The app icon on the Mac's grid: the same drawing as everywhere else, a little smaller in
/// its square, since macOS expects room around an icon's shape.
fn mac_icon(size: u32) -> Image {
    // Apple's template puts an 824-unit shape in a 1024 box. Prism's tile is 880 of its 1024.
    let inner = ((size as f32) * 824.0 / 880.0).round().max(1.0) as u32;
    let drawn = prism_core::icon::render_bgra(inner);
    let mut out = Image::new(size, size);
    let at = ((size - inner) / 2) as i32;
    prism_core::image::copy_rect(&drawn, inner, IRect::new(0, 0, inner as i32, inner as i32), &mut out.data, size, at, at);
    out
}

/// A PNG with its alpha kept, which `prism_core`'s encoder (made for screenshots) drops.
fn encode_rgba(img: &Image) -> Option<Vec<u8>> {
    let mut rgba = img.data.clone();
    for p in rgba.chunks_exact_mut(4) {
        // Out of premultiplied BGRA, into the straight RGBA a PNG holds.
        let a = p[3] as u32;
        let straight = |v: u8| (v as u32 * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8;
        let (b, g, r) = (straight(p[0]), straight(p[1]), straight(p[2]));
        p.copy_from_slice(&[r, g, b, a as u8]);
    }
    let pixmap = tiny_skia::Pixmap::from_vec(
        // tiny-skia wants premultiplied RGBA, and encodes it straight.
        img.data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect(),
        tiny_skia::IntSize::from_wh(img.w, img.h)?,
    )?;
    drop(rgba);
    pixmap.encode_png().ok()
}

fn write_iconset(dir: &Path) -> i32 {
    if std::fs::create_dir_all(dir).is_err() {
        return 2;
    }
    for (points, scale) in [(16, 1), (16, 2), (32, 1), (32, 2), (128, 1), (128, 2), (256, 1), (256, 2), (512, 1), (512, 2)] {
        let name = if scale == 1 { format!("icon_{points}x{points}.png") } else { format!("icon_{points}x{points}@2x.png") };
        let Some(png) = encode_rgba(&mac_icon(points * scale)) else { return 3 };
        if std::fs::write(dir.join(name), png).is_err() {
            return 4;
        }
    }
    0
}

thread_local! {
    static DEMO: RefCell<Vec<Rc<Surface>>> = const { RefCell::new(Vec::new()) };
}

/// Show a dimmed frozen screenshot on every display, with the part under the pointer left
/// bright: the surface on its own, with no overlay. Esc closes it.
fn surface_demo(mtm: MainThreadMarker, seconds: Option<f64>) -> i32 {
    let application = super::application(mtm);
    let displays = capture::displays();
    // Every display is captured before any window goes up. Without the permission there's
    // nothing to capture, and a plain picture stands in so the surface can still be seen.
    let shots: Vec<Image> = displays
        .iter()
        .map(|d| {
            capture::grab_display(d, false).unwrap_or_else(|e| {
                eprintln!("display {}: {e} Showing a plain picture instead.", d.id);
                let mut plain = Image::new(d.pixels.w as u32, d.pixels.h as u32);
                for (i, p) in plain.data.chunks_exact_mut(4).enumerate() {
                    let v = 60 + ((i as u32 % plain.w) * 120 / plain.w) as u8;
                    p.copy_from_slice(&[v, v, v, 255]);
                }
                plain
            })
        })
        .collect();
    for (display, shot) in displays.iter().zip(shots) {
        let mut dim = prism_core::Image::new(shot.w, shot.h);
        prism_core::image::lay(&shot.data, &mut dim.data, shot.w, shot.bounds(), 110);
        let frame = Rc::new(RefCell::new(dim.clone()));
        let lit = RefCell::new(IRect::default());
        let slot: Rc<RefCell<Option<Rc<Surface>>>> = Rc::new(RefCell::new(None));
        let (own, picture) = (slot.clone(), frame.clone());
        let side = (120.0 * display.scale) as i32;
        let made = Surface::open(display, surface::Options::default(), move |event| {
            let Some(surface) = own.borrow().clone() else { return };
            match event {
                surface::Event::KeyDown { key: surface::Key::Escape, .. } => {
                    DEMO.with(|demo| demo.borrow().iter().for_each(|s| s.close()));
                    std::process::exit(0);
                }
                // The pointer's shape can be changed: the arrow while the button is held.
                surface::Event::LeftDown { .. } => surface.set_cursor(surface::Cursor::Arrow),
                surface::Event::LeftUp { .. } => surface.set_cursor(surface::Cursor::Cross),
                // Only the two small squares that changed are composed and shown.
                surface::Event::PointerMove { x, y } => {
                    let now = IRect::new(x - side / 2, y - side / 2, side, side);
                    let before = lit.replace(now);
                    let mut frame = picture.borrow_mut();
                    let w = frame.w;
                    prism_core::image::copy_rect(&dim.data, dim.w, before.intersect(&dim.bounds()), &mut frame.data, w, before.x.max(0), before.y.max(0));
                    prism_core::image::copy_rect(&shot.data, shot.w, now.intersect(&shot.bounds()), &mut frame.data, w, now.x.max(0), now.y.max(0));
                    surface.present(&frame.data, &[before, now]);
                }
                _ => {}
            }
        });
        let Some(surface) = made.map(Rc::new) else { return 2 };
        *slot.borrow_mut() = Some(surface.clone());
        surface.present(&frame.borrow().data, &[IRect::new(0, 0, display.pixels.w, display.pixels.h)]);
        surface.show();
        DEMO.with(|demo| demo.borrow_mut().push(surface));
    }
    if let Some(seconds) = seconds {
        // Unattended: a pointer move handed straight to the first surface, then a picture of
        // what the window server has for it, to check against what was presented.
        super::util::after(seconds * 0.4, || {
            let Some(first) = DEMO.with(|demo| demo.borrow().first().cloned()) else { return };
            let (w, h) = first.size();
            first.deliver(&pointer_event(&first, objc2_app_kit::NSEventType::MouseMoved, (w as i32 / 2, h as i32 / 2), 0));
        });
        super::util::after(seconds * 0.7, || {
            let Some(first) = DEMO.with(|demo| demo.borrow().first().cloned()) else { return };
            if let Some(out) = std::env::var_os("PRISM_SHOT") {
                match capture::grab_window(first.window_number(), first.scale()) {
                    Ok(img) => {
                        write_png(&img, Path::new(&out));
                    }
                    Err(e) => eprintln!("couldn't look at the window: {e}"),
                }
            }
        });
        super::util::after(seconds, || std::process::exit(0));
    }
    application.run();
    0
}

/// A mouse event at a point of `surface`, in its device pixels, to hand to it with
/// [`Surface::deliver`]. It goes to this app's own window and nowhere else.
pub fn pointer_event(surface: &Surface, kind: objc2_app_kit::NSEventType, at: (i32, i32), clicks: isize) -> objc2::rc::Retained<objc2_app_kit::NSEvent> {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags};
    let scale = surface.scale() as f64;
    let (_, h) = surface.size();
    // A window's own coordinates run up from its bottom-left corner, in points.
    let location = objc2_core_foundation::CGPoint { x: (at.0 as f64 + 0.5) / scale, y: (h as f64 - at.1 as f64 - 0.5) / scale };
    let flags = FLAGS.get();
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        location,
        NSEventModifierFlags(flags),
        objc2_foundation::NSProcessInfo::processInfo().systemUptime(),
        surface.window_number() as isize,
        None,
        0,
        clicks,
        1.0,
    )
    .expect("an event")
}

/// One notch of the mouse wheel over a point of `surface`, up or down.
pub fn wheel_event(up: bool) -> Option<objc2::rc::Retained<objc2_app_kit::NSEvent>> {
    use objc2_core_graphics::{CGEvent, CGScrollEventUnit};
    // Made, not posted: it only ever goes to Prism's own window.
    let event = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Line, 1, if up { 1 } else { -1 }, 0, 0)?;
    objc2_app_kit::NSEvent::eventWithCGEvent(&event)
}

thread_local! {
    /// The modifier keys a scripted event says are held, as `NSEventModifierFlags` bits.
    pub static FLAGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A key press to hand to `surface`: `code` is the key's place on the keyboard, and `typed`
/// what it types.
pub fn key_event(surface: &Surface, down: bool, code: u16, typed: &str) -> objc2::rc::Retained<objc2_app_kit::NSEvent> {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
    let text = objc2_foundation::NSString::from_str(typed);
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        if down { NSEventType::KeyDown } else { NSEventType::KeyUp },
        objc2_core_foundation::CGPoint { x: 0.0, y: 0.0 },
        NSEventModifierFlags(FLAGS.get()),
        objc2_foundation::NSProcessInfo::processInfo().systemUptime(),
        surface.window_number() as isize,
        None,
        &text,
        &text,
        false,
        code,
    )
    .expect("an event")
}

/// One of Prism's own windows as it draws itself, for when macOS won't say how it looks on the
/// screen. The blurred backgrounds are the window server's work, and come out plain.
fn drawn(number: u32) -> Option<Image> {
    let window = super::application(MainThreadMarker::new()?).windowWithWindowNumber(number as isize)?;
    let view = window.contentView()?;
    // The frame around the content too, for its title bar.
    let view = unsafe { view.superview() }.unwrap_or(view);
    let bounds = view.bounds();
    let rep = view.bitmapImageRepForCachingDisplayInRect(bounds)?;
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    capture::image_from(&*rep.CGImage()?, rep.pixelsWide() as u32, rep.pixelsHigh() as u32)
}

/// Open one of Prism's windows, as the running app would, and keep a picture of it.
fn selftest_window(mtm: MainThreadMarker, what: &str, out: &str) -> i32 {
    use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua};
    let application = super::application(mtm);
    application.setMainMenu(Some(&super::main_menu(mtm)));
    let name = unsafe { if std::env::var_os("PRISM_DARK").is_some() { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
    application.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    super::app::start(None, true);
    let number: Box<dyn Fn() -> Option<u32>> = match what {
        "welcome" => {
            super::welcome::open();
            Box::new(super::welcome::window_number)
        }
        "permission" => {
            super::welcome::open_permission();
            Box::new(super::welcome::window_number)
        }
        "popup" => {
            // A picture to show in it: bands of colour, the shape of a screen.
            let mut shot = Image::new(1440, 900);
            for (i, p) in shot.data.chunks_exact_mut(4).enumerate() {
                let (x, y) = (i as u32 % 1440, i as u32 / 1440);
                p.copy_from_slice(&[(60 + x / 8) as u8, (90 + y / 6) as u8, 200u8.saturating_sub((x / 12) as u8), 255]);
            }
            let thumb = super::pixels::thumbnail(&shot, 192, 116);
            super::toast::show_for("Saved \u{00B7} click to show", "Screenshot 2026-12-06 21.07.57.png", Some(&thumb), None, super::toast::Click::None, 60_000);
            Box::new(super::toast::window_number)
        }
        page => {
            let index = ["settings-general", "settings-shortcuts", "settings-capturing", "settings-saving"].iter().position(|name| *name == page).unwrap_or(0);
            super::settings_win::open_at(Some(index));
            Box::new(super::settings_win::window_number)
        }
    };
    let out = out.to_string();
    super::util::after(1.2, move || {
        let scale = capture::displays().first().map_or(2.0, |d| d.scale);
        let code = match number().map(|number| capture::grab_window(number, scale).or_else(|e| drawn(number).ok_or(e))) {
            Some(Ok(img)) => {
                if encode_rgba(&img).is_some_and(|png| std::fs::write(&out, png).is_ok()) { 0 } else { 3 }
            }
            Some(Err(e)) => {
                eprintln!("couldn't look at the window: {e}");
                2
            }
            None => 4,
        };
        super::app::stop();
        std::process::exit(code);
    });
    application.run();
    0
}

/// Work Settings the way its controls do, and check what comes of it.
fn selftest_settings(mtm: MainThreadMarker) -> i32 {
    use super::{app, settings_win};
    let application = super::application(mtm);
    application.setMainMenu(Some(&super::main_menu(mtm)));
    app::start(None, true);
    let file = app::settings_path();
    let on_disk = move || -> serde_json::Value { std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default() };
    let failed = std::rc::Rc::new(std::cell::Cell::new(0));
    let say = {
        let failed = failed.clone();
        move |ok: bool, what: &str| {
            println!("{} {what}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                failed.set(failed.get() + 1);
            }
        }
    };
    super::util::after(0.5, move || {
        say(super::menubar_shown(), "Prism is in the menu bar");
        let menu = super::menubar::titles();
        say(
            menu == ["Capture Region", "Capture Screen", "Copy Text from Screen", "-", "Open Screenshots Folder", "Settings\u{2026}", "-", "Quit Prism"],
            &format!("its menu offers what the Windows tray menu does ({})", menu.join(", ")),
        );
        // Settings, chosen from the menu as a click would choose it.
        super::menubar::choose(5);
        say(settings_win::window_number().is_some(), "Settings opens from the menu");
        settings_win::open_at(Some(2));
        // The magnifier's switch, off. 11 and 13 are the tags Settings gives the controls.
        say(settings_win::press(11, 0) && on_disk()["magnifier"] == false, "turning a switch off is saved to the settings file");
        say(settings_win::press(13, 2) && on_disk()["quick_finish"] == "ctrl", "a choice from a pop-up menu is saved (finish straight away with Command)");
        settings_win::open_at(Some(1));
        settings_win::record(1, "Cmd+Shift+9");
        let saved = on_disk()["hotkeys"]["screen"] == "Cmd+Shift+9";
        say(saved, "a recorded shortcut is saved");
        // Registered: registering the same keys again under another number is refused.
        let taken = super::hotkey::register(99, "Cmd+Shift+9").is_err();
        super::hotkey::unregister(99);
        say(taken, "and it's registered with the system");
        settings_win::record(1, "Cmd+Shift+1");
        say(on_disk()["hotkeys"]["screen"] == "Cmd+Shift+1", "and can be put back");
        // The file edited from outside: read again the next time the settings are asked for.
        let mut edited = on_disk();
        edited["magnifier"] = true.into();
        edited["file_name"] = "Shot {date}".into();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let _ = std::fs::write(app::settings_path(), serde_json::to_string_pretty(&edited).unwrap_or_default());
        let now = app::settings_snapshot();
        say(now.is_some_and(|s| s.magnifier && s.file_name == "Shot {date}"), "a change made to the settings file from outside is picked up");
        app::stop();
        std::process::exit(if failed.get() == 0 { 0 } else { 1 });
    });
    application.run();
    0
}
