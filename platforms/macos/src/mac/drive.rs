//! `--selftest-drive`: a whole capture from start to finish, with nobody at the keyboard.
//!
//! The steps are events made here and handed straight to Prism's own windows, which then take
//! them exactly as they would the system's. Nothing goes through the system's event queue, so
//! whatever app is in front never hears of it. Each step says what it found, and keeps a
//! picture of the overlay's window as the window server has it.

use super::{FLAGS, key_event, pointer_event, write_png};
use crate::mac::app::{self, Command};
use crate::mac::{capture, overlay, toast, util};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSEventType, NSPasteboard, NSPasteboardItem, NSPasteboardType};
use objc2_foundation::{NSArray, NSData};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

const SHIFT: usize = 1 << 17;
const COMMAND: usize = 1 << 20;

thread_local! {
    // An Option, since an empty PathBuf can only be made in a constant from Rust 1.91 on.
    static OUT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static FAILED: Cell<u32> = const { Cell::new(0) };
}

fn say(ok: bool, what: &str) {
    println!("{} {what}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        FAILED.set(FAILED.get() + 1);
    }
}

/// Everything on the clipboard, to put back afterwards.
struct Clipboard(Vec<Vec<(Retained<NSPasteboardType>, Retained<NSData>)>>);

impl Clipboard {
    fn keep() -> Clipboard {
        let board = NSPasteboard::generalPasteboard();
        let items = board.pasteboardItems().map(|items| items.iter().map(|item| item.types().iter().filter_map(|kind| item.dataForType(&kind).map(|data| (kind, data))).collect()).collect());
        Clipboard(items.unwrap_or_default())
    }

    fn put_back(&self) {
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        let items: Vec<Retained<NSPasteboardItem>> = self
            .0
            .iter()
            .map(|kinds| {
                let item = NSPasteboardItem::new();
                for (kind, data) in kinds {
                    item.setData_forType(data, kind);
                }
                item
            })
            .collect();
        if !items.is_empty() {
            let writers: Vec<&objc2::runtime::ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>> = items.iter().map(|item| objc2::runtime::ProtocolObject::from_ref(&**item)).collect();
            board.writeObjects(&NSArray::from_slice(&writers));
        }
    }
}

fn kinds_on_clipboard() -> Vec<String> {
    NSPasteboard::generalPasteboard().types().map(|kinds| kinds.iter().map(|kind| kind.to_string()).collect()).unwrap_or_default()
}

fn text_on_clipboard() -> String {
    NSPasteboard::generalPasteboard().stringForType(unsafe { objc2_app_kit::NSPasteboardTypeString }).map(|text| text.to_string()).unwrap_or_default()
}

fn mouse(kind: NSEventType, at: (i32, i32), clicks: isize) {
    if let Some(surface) = overlay::surface_of(0) {
        surface.deliver(&pointer_event(&surface, kind, at, clicks));
    }
}

/// Press and let go of a key: its place on the keyboard, and what it types.
fn key(code: u16, typed: &str) {
    if let Some(surface) = overlay::surface_of(0) {
        surface.deliver(&key_event(&surface, true, code, typed));
    }
    if let Some(surface) = overlay::surface_of(0) {
        surface.deliver(&key_event(&surface, false, code, typed));
    }
}

fn drag(from: (i32, i32), to: (i32, i32)) {
    mouse(NSEventType::MouseMoved, from, 0);
    mouse(NSEventType::LeftMouseDown, from, 1);
    for step in 1..=8 {
        let at = (from.0 + (to.0 - from.0) * step / 8, from.1 + (to.1 - from.1) * step / 8);
        mouse(NSEventType::LeftMouseDragged, at, 1);
    }
    mouse(NSEventType::LeftMouseUp, to, 1);
}

/// Keep a picture of the overlay's window, as the window server has it.
fn picture(name: &str) -> Option<prism_core::Image> {
    let surface = overlay::surface_of(0)?;
    let shot = capture::grab_window(surface.window_number(), surface.scale()).ok()?;
    write_png(&shot, &OUT.with(|out| out.borrow().as_deref().unwrap_or(Path::new("")).join(format!("{name}.png"))));
    Some(shot)
}

/// A live overlay's window is kept out of captures, its own included. So its picture is put
/// together the way the window server does it: the see-through frame over the screen beneath.
fn live_picture(name: &str) {
    let Some(mut frame) = overlay::frame_of(0) else { return };
    let Some(display) = capture::displays().first().cloned() else { return };
    let Ok(screen) = capture::grab_display(&display, false) else { return };
    for (over, under) in frame.data.chunks_exact_mut(4).zip(screen.data.chunks_exact(4)) {
        let clear = 255 - over[3] as u32;
        for c in 0..3 {
            over[c] = (over[c] as u32 + under[c] as u32 * clear / 255).min(255) as u8;
        }
        over[3] = 255;
    }
    write_png(&frame, &OUT.with(|out| out.borrow().as_deref().unwrap_or(Path::new("")).join(format!("{name}.png"))));
}

/// How far apart two pictures are, a pixel on average, on a scale of 0 to 255.
fn apart(a: &prism_core::Image, b: &prism_core::Image) -> f64 {
    if a.w != b.w || a.h != b.h {
        return 255.0;
    }
    let total: u64 = a.data.chunks_exact(4).zip(b.data.chunks_exact(4)).map(|(p, q)| (0..3).map(|c| p[c].abs_diff(q[c]) as u64).sum::<u64>()).sum();
    total as f64 / (a.w as f64 * a.h as f64 * 3.0)
}

fn newest_in(dir: &Path) -> Option<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.filter_map(|entry| entry.ok().map(|entry| entry.path())).filter(|path| path.extension().is_some_and(|ext| ext == "png")).collect();
    files.sort_by_key(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok());
    files.pop()
}

pub fn run(mtm: MainThreadMarker, out: &Path) -> i32 {
    let _ = std::fs::create_dir_all(out);
    OUT.with(|slot| *slot.borrow_mut() = Some(out.to_path_buf()));
    let saves = out.join("saved");
    let _ = std::fs::remove_dir_all(&saves);
    let application = crate::mac::application(mtm);
    application.setMainMenu(Some(&crate::mac::main_menu(mtm)));
    app::start(None, true);
    let kept = std::rc::Rc::new(Clipboard::keep());
    let folder = saves.to_string_lossy().into_owned();
    app::update_settings(|s| {
        s.save_dir = folder.clone();
        s.live_capture = false;
        s.onboarded = true;
        s.quick_finish = prism_core::settings::QuickFinish::Off;
        s.auto_tool = None;
        s.save_copies = false;
    });
    let display = capture::displays().first().cloned().expect("a display");
    let (w, h) = (display.pixels.w, display.pixels.h);
    // A region in the middle of the screen, and points inside it.
    let (left, top, right, bottom) = (w / 4, h / 4, w * 3 / 4, h * 3 / 4);
    let inside = move |fx: f32, fy: f32| (left + ((right - left) as f32 * fx) as i32, top + ((bottom - top) as f32 * fy) as i32);

    let mut steps: Vec<Box<dyn FnOnce()>> = Vec::new();
    // --- A frozen capture: choose, draw, type, undo, copy.
    steps.push(Box::new(|| {
        app::run(Command::Region);
        say(overlay::is_open(), "the shortcut's command opens the overlay");
    }));
    steps.push(Box::new(move || {
        mouse(NSEventType::MouseMoved, (w / 3, h / 3), 0);
    }));
    steps.push(Box::new(move || {
        let (shown, composed) = (picture("1-hover"), overlay::frame_of(0));
        let close = shown.zip(composed).map(|(shown, composed)| apart(&shown, &composed));
        say(close.is_some_and(|d| d < 2.5), &format!("the window shows the frame the overlay composed, pixel for pixel (apart by {:.2} of 255 on average)", close.unwrap_or(255.0)));
        drag((left, top), (right, bottom));
    }));
    steps.push(Box::new(move || {
        say(picture("2-chosen").is_some(), "a region is chosen by dragging");
        // The wheel changes the size: the toolbar's size dot, and so the frame, changes with it.
        BEFORE.with(|before| *before.borrow_mut() = overlay::frame_of(0));
        if let (Some(surface), Some(turn)) = (overlay::surface_of(0), super::wheel_event(true)) {
            surface.deliver(&turn);
        }
    }));
    steps.push(Box::new(move || {
        let before = BEFORE.with(|before| before.borrow_mut().take());
        say(before.zip(overlay::frame_of(0)).is_some_and(|(a, b)| apart(&a, &b) > 0.0), "the wheel changes the size");
        // A right-click before anything is drawn chooses again, and a drag chooses a new region.
        mouse(NSEventType::RightMouseDown, inside(0.5, 0.5), 1);
        mouse(NSEventType::RightMouseUp, inside(0.5, 0.5), 1);
        drag((left, top), (right, bottom));
    }));
    steps.push(Box::new(move || {
        // R for the rectangle, A for the arrow, each drawn with a drag.
        key(15, "r");
        drag(inside(0.1, 0.15), inside(0.4, 0.5));
        key(0, "a");
        drag(inside(0.5, 0.7), inside(0.8, 0.3));
        // H for the highlighter, with a freehand stroke.
        key(4, "h");
        drag(inside(0.15, 0.75), inside(0.45, 0.78));
    }));
    steps.push(Box::new(move || {
        // T, a click where the text goes, and typing through the input system.
        key(17, "t");
        let at = inside(0.55, 0.12);
        mouse(NSEventType::MouseMoved, at, 0);
        mouse(NSEventType::LeftMouseDown, at, 1);
        mouse(NSEventType::LeftMouseUp, at, 1);
        for (code, typed) in [(4u16, "H"), (34, "i"), (49, " "), (46, "M"), (0, "a"), (8, "c")] {
            FLAGS.set(if typed.chars().all(char::is_uppercase) && typed != " " { SHIFT } else { 0 });
            key(code, typed);
        }
        FLAGS.set(0);
    }));
    steps.push(Box::new(|| {
        picture("3-drawn");
        // Esc finishes typing and leaves the capture open.
        key(53, "\u{1b}");
        say(overlay::is_open(), "Esc finishes typing, and the capture stays open");
    }));
    steps.push(Box::new(|| {
        BEFORE.with(|before| *before.borrow_mut() = overlay::frame_of(0));
        FLAGS.set(COMMAND);
        key(6, "z");
        FLAGS.set(0);
    }));
    steps.push(Box::new(|| {
        let before = BEFORE.with(|before| before.borrow_mut().take());
        picture("4-undone");
        say(before.zip(overlay::frame_of(0)).is_some_and(|(a, b)| apart(&a, &b) > 0.0), "Command-Z undoes the last thing drawn");
        FLAGS.set(COMMAND);
        key(8, "c");
        FLAGS.set(0);
        say(!overlay::is_open(), "Command-C finishes the capture and closes the overlay");
    }));
    steps.push(Box::new(|| {
        let kinds = kinds_on_clipboard();
        say(kinds.iter().any(|k| k == "public.png") && kinds.iter().any(|k| k == "public.tiff"), &format!("the capture is on the clipboard as PNG and TIFF ({})", kinds.join(", ")));
        say(toast::window_number().is_some(), "a popup confirms it");
        if let Some(number) = toast::window_number()
            && let Ok(shot) = capture::grab_window(number, 2.0)
        {
            write_png(&shot, &OUT.with(|out| out.borrow().as_deref().unwrap_or(Path::new("")).join("5-popup.png")));
        }
    }));
    // --- Pick what's under the pointer with a click, and save it.
    steps.push(Box::new(move || {
        app::run(Command::Region);
        let at = (w / 2, h / 2);
        mouse(NSEventType::MouseMoved, at, 0);
        mouse(NSEventType::LeftMouseDown, at, 1);
        mouse(NSEventType::LeftMouseUp, at, 1);
    }));
    steps.push(Box::new(move || {
        picture("6-picked");
        FLAGS.set(COMMAND);
        key(1, "s");
        FLAGS.set(0);
        say(!overlay::is_open(), "a click picks the window or screen under the pointer, and Command-S finishes");
    }));
    let folder = saves.clone();
    steps.push(Box::new(move || {
        let saved = newest_in(&folder);
        say(saved.is_some(), &format!("the capture is saved in the folder from Settings ({})", saved.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    }));
    // --- A double-click on the region finishes as Return does.
    steps.push(Box::new(move || {
        app::update_settings(|s| s.enter_action = prism_core::settings::EnterAction::Save);
        app::run(Command::Region);
        drag((left, top), (right, bottom));
        // V for Select, which is the tool a double-click finishes with.
        key(9, "v");
        let at = inside(0.5, 0.5);
        mouse(NSEventType::LeftMouseDown, at, 1);
        mouse(NSEventType::LeftMouseUp, at, 1);
        mouse(NSEventType::LeftMouseDown, at, 2);
        mouse(NSEventType::LeftMouseUp, at, 2);
        say(!overlay::is_open(), "a double-click on the region finishes the capture");
        app::update_settings(|s| s.enter_action = prism_core::settings::EnterAction::Copy);
    }));
    steps.push(Box::new(|| {}));
    // --- Save As: the panel comes up, and cancelling it goes back to the capture.
    steps.push(Box::new(move || {
        app::run(Command::Region);
        drag((left, top), (right, bottom));
        FLAGS.set(COMMAND | SHIFT);
        key(1, "S");
        FLAGS.set(0);
    }));
    steps.push(Box::new(move || {
        let panel_up = crate::mac::application(mtm).modalWindow().is_some();
        say(panel_up, "Shift-Command-S brings up the Save panel");
        if panel_up {
            crate::mac::application(mtm).abortModal();
        }
    }));
    steps.push(Box::new(|| {
        say(overlay::is_open(), "cancelling the Save panel goes back to the capture");
        key(53, "\u{1b}");
        say(!overlay::is_open(), "Esc closes it without capturing");
    }));
    // --- Live: the screen keeps running under a see-through surface until a region is chosen.
    steps.push(Box::new(move || {
        app::update_settings(|s| s.live_capture = true);
        app::run(Command::Region);
        mouse(NSEventType::MouseMoved, (w / 3, h / 3), 0);
        say(overlay::is_live(0) == Some(true), "with live capture on, the overlay opens over the running screen");
    }));
    steps.push(Box::new(move || {
        live_picture("7-live");
        let started = std::time::Instant::now();
        for i in 0..10 {
            mouse(NSEventType::MouseMoved, (w / 3 + i * 9, h / 3 + i * 5), 0);
        }
        let took = started.elapsed();
        say(took.as_millis() < 120, &format!("the pointer isn't held up by the live magnifier (ten moves took {took:?})"));
    }));
    steps.push(Box::new(move || {
        live_picture("8-live-magnifier");
        drag((left, top), (right, bottom));
        say(overlay::is_live(0) == Some(false), "choosing a region captures the screen at that moment");
    }));
    steps.push(Box::new(move || {
        picture("9-live-chosen");
        FLAGS.set(COMMAND);
        key(1, "s");
        FLAGS.set(0);
    }));
    let (folder, region) = (saves.clone(), prism_core::IRect::new(left, top, right - left + 1, bottom - top + 1));
    steps.push(Box::new(move || {
        // What was saved should be the screen itself: not darkened by the overlay that was
        // over it when it was captured. Two captures of a screen that's showing something
        // moving are never quite the same, so how far apart two plain ones are is the measure.
        let saved = newest_in(&folder).and_then(|path| std::fs::read(path).ok()).as_deref().and_then(decode);
        let (plain, again) = (capture::grab(region, false).ok(), capture::grab(region, false).ok());
        let moving = plain.as_ref().zip(again.as_ref()).map_or(0.0, |(a, b)| apart(a, b));
        let same = saved.zip(plain).map(|(saved, plain)| apart(&saved, &plain));
        say(same.is_some_and(|d| d < 8.0 + moving), &format!("the live capture is of the screen without the overlay in it (apart from a fresh capture by {:.2} of 255; the dimmed overlay would put it over 30)", same.unwrap_or(255.0)));
    }));
    // --- The last region again, straight away and opened to mark up.
    let folder = saves.clone();
    steps.push(Box::new(move || {
        app::update_settings(|s| {
            s.live_capture = false;
            s.enter_action = prism_core::settings::EnterAction::Save;
        });
        let before = std::fs::read_dir(&folder).map(|d| d.count()).unwrap_or(0);
        app::run(Command::Last);
        util::after(0.6, move || say(std::fs::read_dir(&folder).map(|d| d.count()).unwrap_or(0) == before + 1, "\u{201C}the last region again\u{201D} saves it straight away, with no overlay"));
    }));
    steps.push(Box::new(|| {}));
    steps.push(Box::new(|| {
        app::run(Command::LastMarkup);
        say(overlay::is_open(), "\u{201C}mark up the last region\u{201D} opens the overlay with it chosen");
    }));
    steps.push(Box::new(|| {
        picture("10-last-markup");
        key(53, "\u{1b}");
    }));
    // --- Copy text: the words on the capture come back from Vision.
    steps.push(Box::new(|| {
        crate::mac::clipboard::set_text("");
        app::run(Command::Text);
    }));
    let kept_at_end = kept.clone();
    steps.push(Box::new(move || {
        picture("11-text-mode");
        // The whole screen: F takes it, and in text mode that reads it straight away.
        key(3, "f");
        say(!overlay::is_open(), "in text mode, F reads the whole screen and closes");
        // Vision can take a long while the first time it's used after the Mac starts.
        wait_for_text(std::time::Instant::now(), kept_at_end);
    }));
    for (i, step) in steps.into_iter().enumerate() {
        util::after(0.8 + i as f64 * 0.7, step);
    }
    application.run();
    0
}

thread_local! {
    static BEFORE: RefCell<Option<prism_core::Image>> = const { RefCell::new(None) };
}

/// Look at the clipboard until the text Vision read is on it, then finish up.
fn wait_for_text(since: std::time::Instant, kept: std::rc::Rc<Clipboard>) {
    let read = text_on_clipboard();
    if read.trim().is_empty() && since.elapsed().as_secs() < 60 {
        return util::after(0.5, move || wait_for_text(since, kept));
    }
    let first: String = read.lines().next().unwrap_or("").chars().take(60).collect();
    say(!read.trim().is_empty(), &format!("the text Vision read is on the clipboard after {:.1?} (it starts \u{201C}{first}\u{201D})", since.elapsed()));
    toast::close();
    kept.put_back();
    app::stop();
    let failed = FAILED.get();
    println!("{}", if failed == 0 { "all steps passed".to_string() } else { format!("{failed} step(s) failed") });
    std::process::exit(if failed == 0 { 0 } else { 1 });
}

/// A saved PNG back as a picture.
pub fn decode(png: &[u8]) -> Option<prism_core::Image> {
    let pixmap = tiny_skia::Pixmap::decode_png(png).ok()?;
    let data = pixmap.data().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    prism_core::Image::from_bgra(pixmap.width(), pixmap.height(), data)
}
