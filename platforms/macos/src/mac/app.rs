//! The resident part: the settings, the shortcuts, the commands, and finishing captures
//! (clipboard, files, OCR) once the overlay is gone.
//!
//! Idle cost is one thread asleep in the run loop. Encoding, saving and OCR run on short-lived
//! worker threads that hand their result back to the main thread.

use super::overlay::{self, Finished, Mode, Outcome};
use super::util::{self, APP_NAME};
use super::{capture, clipboard, hotkey, menubar, pixels, settings_win, system, toast, welcome};
use prism_core::settings::{EnterAction, Loaded, Settings};
use prism_core::{IRect, Image, naming};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

const HK_REGION: u32 = 1;
const HK_SCREEN: u32 = 2;
const HK_TEXT: u32 = 3;
const HK_LAST: u32 = 4;
const HK_LAST_MARKUP: u32 = 5;
/// The shortcut ids in the order the settings window lists them: region, screen, text, the
/// last region straight away and to mark up.
pub const HOTKEY_SLOTS: [u32; 5] = [HK_REGION, HK_SCREEN, HK_TEXT, HK_LAST, HK_LAST_MARKUP];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Region,
    Screen,
    Text,
    /// The last region again, captured straight away.
    Last,
    /// The last region again, chosen and ready to mark up.
    LastMarkup,
    Settings,
    /// The welcome, again.
    Welcome,
    Quit,
}

impl Command {
    pub fn parse(s: &str) -> Option<Command> {
        match s.trim_start_matches('-') {
            "region" => Some(Command::Region),
            "screen" | "fullscreen" => Some(Command::Screen),
            "text" | "ocr" => Some(Command::Text),
            "last" | "again" => Some(Command::Last),
            "last-markup" => Some(Command::LastMarkup),
            "settings" => Some(Command::Settings),
            "welcome" => Some(Command::Welcome),
            "quit" => Some(Command::Quit),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Command::Region => "region",
            Command::Screen => "screen",
            Command::Text => "text",
            Command::Last => "last",
            Command::LastMarkup => "last-markup",
            Command::Settings => "settings",
            Command::Welcome => "welcome",
            Command::Quit => "quit",
        }
    }
    /// Whether this needs to see the screen.
    fn captures(self) -> bool {
        matches!(self, Command::Region | Command::Screen | Command::Text | Command::Last | Command::LastMarkup)
    }
}

struct App {
    settings: Settings,
    path: PathBuf,
    mtime: Option<SystemTime>,
    /// False when the file on disk didn't parse or couldn't be read: we never overwrite what the
    /// user wrote.
    writable: bool,
    /// The file is there but couldn't be read, so it's tried again until it can be.
    unread: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// The settings window is listening for a new shortcut, so Prism's own are let go until
    /// it's done. Otherwise pressing one there would start a capture.
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    /// Prism is on its way out: it finishes the captures under way and starts nothing new.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
    /// It has waited for them for as long as it will.
    static WAITED_ENOUGH: Cell<bool> = const { Cell::new(false) };
    /// The popup about the settings file not being writable has been shown since it last saved.
    static SAVE_FAILURE_SHOWN: Cell<bool> = const { Cell::new(false) };
    /// Counts the reads of text: one that's still the latest a second after it began gets a
    /// note saying it's under way.
    static READING: Cell<u32> = const { Cell::new(0) };
    /// A capture that was asked for while Prism wasn't allowed to record the screen. It runs
    /// once it is.
    static WAITING: Cell<Option<Command>> = const { Cell::new(None) };
}

/// Captures under way: what quitting waits for.
static UNDERWAY: AtomicUsize = AtomicUsize::new(0);

/// Counted in [`UNDERWAY`] for as long as it's held, however the work ends. It's held until
/// what the work came to has been dealt with on the main thread, so nothing falls in between.
struct Underway;

impl Underway {
    fn begin() -> Underway {
        UNDERWAY.fetch_add(1, Ordering::SeqCst);
        Underway
    }
}

impl Drop for Underway {
    fn drop(&mut self) {
        UNDERWAY.fetch_sub(1, Ordering::SeqCst);
    }
}

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.borrow_mut().as_mut().map(f))
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// What a new settings file starts as on a Mac: `prism-core`'s, with Mac shortcuts in place of
/// the Windows ones.
pub fn mac_defaults() -> Settings {
    let mut s = Settings::default();
    let [region, screen, text, last, last_markup] = hotkey::DEFAULTS.map(String::from);
    s.hotkeys = prism_core::settings::Hotkeys { region, region_alt: String::new(), screen, text, last, last_markup };
    s
}

/// Read a settings file's text. A shortcut the file doesn't mention takes the Mac default
/// rather than `prism-core`'s, which is a Windows key a Mac keyboard doesn't have.
pub fn load_settings(text: Option<&str>) -> Loaded {
    let Some(text) = text else { return Loaded::Missing(mac_defaults()) };
    let filled = serde_json::from_str::<serde_json::Value>(text).ok().and_then(|mut file| {
        let root = file.as_object_mut()?;
        let keys = root.entry("hotkeys").or_insert_with(|| serde_json::json!({})).as_object_mut()?;
        for (name, default) in ["region", "screen", "text", "last", "last_markup"].into_iter().zip(hotkey::DEFAULTS) {
            keys.entry(name).or_insert_with(|| default.into());
        }
        serde_json::to_string(&file).ok()
    });
    match Settings::load(Some(filled.as_deref().unwrap_or(text))) {
        Loaded::Invalid(_, why) => Loaded::Invalid(mac_defaults(), why),
        other => other,
    }
}

/// How saving the settings file went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Saved {
    #[default]
    Yes,
    /// The file on disk has an error in it, so it's left as the user wrote it. The change works
    /// until Prism quits.
    FileHasError,
    /// The file on disk couldn't be read, so it's left alone. The change works until the file can
    /// be read, or Prism quits.
    CouldNotRead,
    /// The file couldn't be written: the disk is full, the folder is read-only, or the like.
    /// The file is as it was, and the change works until Prism quits.
    CouldNotWrite,
}

/// How often a settings file that couldn't be read is tried again, in seconds.
const UNREAD_EVERY: f64 = 3.0;

fn try_unread() {
    let unread = with(|a| {
        if a.unread {
            a.reload_if_changed();
        }
        a.unread
    });
    if unread == Some(true) {
        util::after(UNREAD_EVERY, try_unread);
    }
}

impl App {
    /// Write the settings file, all of it or none of it.
    fn save_settings(&mut self) -> Saved {
        toast::set_position(self.settings.popup_position);
        if !self.writable {
            return if self.unread { Saved::CouldNotRead } else { Saved::FileHasError };
        }
        // Changed since it was read, perhaps into something that can't be made out. Then it's
        // left alone too, and `reload_if_changed` says so when it next looks.
        if mtime(&self.path) != self.mtime {
            match Settings::read(&self.path, 1, load_settings) {
                Loaded::Invalid(..) => return Saved::FileHasError,
                Loaded::Unreadable(..) => return Saved::CouldNotRead,
                Loaded::Ok(_) | Loaded::Missing(_) => {}
            }
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match util::write_atomic(&self.path, self.settings.to_json().as_bytes()) {
            Ok(()) => {
                self.mtime = mtime(&self.path);
                Saved::Yes
            }
            Err(e) => {
                util::log(&format!("settings: couldn't write {}: {e}", self.path.display()));
                Saved::CouldNotWrite
            }
        }
    }

    /// Save after something Prism itself changed: the last tool, the last region, a first-run
    /// answer. There's no window to say it in, so a failure gets a popup, once: every capture
    /// would otherwise bring it up again.
    fn save_quietly(&mut self) {
        let saved = self.save_settings();
        if saved == Saved::CouldNotWrite && !SAVE_FAILURE_SHOWN.with(|shown| shown.replace(true)) {
            toast::show(
                "Couldn\u{2019}t save your settings",
                &format!("{APP_NAME} can\u{2019}t write to {}. Changes last until it quits.", util::tilde(&self.path)),
                None,
                None,
                toast::Click::Reveal(self.path.clone()),
            );
        } else if saved == Saved::Yes {
            SAVE_FAILURE_SHOWN.with(|shown| shown.set(false));
        }
    }

    /// Pick up edits made to the settings file since we last read it.
    fn reload_if_changed(&mut self) {
        let now = mtime(&self.path);
        if now == self.mtime && !self.unread {
            return;
        }
        self.mtime = now;
        let was_unread = std::mem::take(&mut self.unread);
        match Settings::read(&self.path, if was_unread { 1 } else { 4 }, load_settings) {
            Loaded::Ok(s) => {
                self.settings = s;
                toast::set_position(self.settings.popup_position);
                self.writable = true;
                let _ = self.register_hotkeys();
                menubar::refresh(&self.settings);
                // Settings shows them too, if it's open. Once this is done with the app's state.
                util::after(0.0, settings_win::refresh);
            }
            // Deleted since: there's nothing of the user's left to overwrite.
            Loaded::Missing(_) => self.writable = true,
            Loaded::Invalid(_, err) => {
                self.writable = false;
                toast::show("Settings file has an error", &err, None, None, toast::Click::Open(self.path.clone()));
            }
            Loaded::Unreadable(_, err) => {
                self.writable = false;
                self.unread = true;
                if !was_unread {
                    self.say_unread("Keeping the settings in use until it can be read.", &err);
                }
            }
        }
    }

    /// Say that the settings file couldn't be read, and keep trying it.
    fn say_unread(&self, meanwhile: &str, why: &str) {
        toast::show("Couldn\u{2019}t read your settings file", &format!("{meanwhile} {why}"), None, None, toast::Click::Reveal(self.path.clone()));
        util::after(UNREAD_EVERY, try_unread);
    }

    /// Register all shortcuts; returns the ones that failed, as (id, message). Does nothing
    /// while the settings window is recording a shortcut: they're registered when it's done.
    fn register_hotkeys(&self) -> Vec<(u32, String)> {
        if PAUSED.with(|p| p.get()) {
            return Vec::new();
        }
        let h = &self.settings.hotkeys;
        [(HK_REGION, &h.region), (HK_SCREEN, &h.screen), (HK_TEXT, &h.text), (HK_LAST, &h.last), (HK_LAST_MARKUP, &h.last_markup)]
            .into_iter()
            .filter_map(|(id, text)| hotkey::register(id, text).err().map(|e| (id, e)))
            .collect()
    }

    fn save_dir(&self) -> PathBuf {
        if self.settings.save_dir.trim().is_empty() { util::default_save_dir() } else { util::expand_tilde(&self.settings.save_dir) }
    }
}

/// What the settings window shows: the settings as they are now.
pub fn settings_snapshot() -> Option<Settings> {
    with(|a| {
        a.reload_if_changed();
        a.settings.clone()
    })
}

/// How a change from the settings window went.
#[derive(Debug, Default)]
pub struct Applied {
    /// Whether the change reached the settings file.
    pub saved: Saved,
    /// Shortcuts that couldn't be registered, by their place in the settings window.
    pub hotkey_problems: Vec<(usize, String)>,
}

/// Make one change from the settings window, save it, and put it into effect. Only what
/// changed is re-applied: shortcuts are registered again only if they changed.
pub fn update_settings(change: impl FnOnce(&mut Settings)) -> Applied {
    let Some((saved, keys_changed)) = with(|a| {
        // First what the file says now: the change is made to that, not to what it used to say.
        a.reload_if_changed();
        let before = a.settings.clone();
        change(&mut a.settings);
        let saved = a.save_settings();
        let keys_changed = before.hotkeys != a.settings.hotkeys;
        if keys_changed {
            menubar::refresh(&a.settings);
        }
        (saved, keys_changed)
    }) else {
        return Applied { saved: Saved::CouldNotWrite, ..Applied::default() };
    };
    let failed = if keys_changed { with(|a| a.register_hotkeys()).unwrap_or_default() } else { Vec::new() };
    let hotkey_problems = failed.into_iter().filter_map(|(id, message)| HOTKEY_SLOTS.iter().position(|slot| *slot == id).map(|at| (at, message))).collect();
    Applied { saved, hotkey_problems }
}

/// Let go of Prism's shortcuts while the settings window records a new one (`true`), and take
/// them back afterwards (`false`).
pub fn pause_shortcuts(paused: bool) {
    PAUSED.with(|p| p.set(paused));
    if paused {
        release_all();
    } else {
        let _ = with(|a| a.register_hotkeys());
    }
}

/// Let go of every shortcut.
fn release_all() {
    for id in HOTKEY_SLOTS {
        hotkey::unregister(id);
    }
}

/// Where captures are saved now.
pub fn current_save_dir() -> PathBuf {
    with(|a| a.save_dir()).unwrap_or_else(util::default_save_dir)
}

/// Where the settings file is.
pub fn settings_path() -> PathBuf {
    with(|a| a.path.clone()).unwrap_or_else(|| util::data_dir_path().join("settings.json"))
}

fn on_hotkey(id: u32) {
    match id {
        HK_REGION => run(Command::Region),
        HK_SCREEN => run(Command::Screen),
        HK_TEXT => run(Command::Text),
        HK_LAST => run(Command::Last),
        HK_LAST_MARKUP => run(Command::LastMarkup),
        _ => {}
    }
}

/// Set up state, the menu-bar item and the shortcuts. `first_command` runs once everything is
/// ready.
pub fn start(first_command: Option<Command>, background: bool) {
    let path = util::data_dir().join("settings.json");
    let mut unread = None;
    let (settings, first_run, writable, load_error) = match Settings::read(&path, 10, load_settings) {
        Loaded::Ok(s) => (s, false, true, None),
        Loaded::Missing(s) => (s, true, true, None),
        Loaded::Invalid(s, e) => (s, false, false, Some(e)),
        Loaded::Unreadable(_, e) => {
            unread = Some(e);
            (mac_defaults(), false, false, None)
        }
    };
    let mut app = App { settings, path: path.clone(), mtime: mtime(&path), writable, unread: unread.is_some() };
    toast::set_position(app.settings.popup_position);
    if first_run {
        app.save_quietly();
    }
    menubar::add(&app.settings);
    hotkey::install(on_hotkey);
    let failures: Vec<String> = app.register_hotkeys().into_iter().map(|(_, message)| message).collect();
    // Someone new gets the welcome. A command from a launcher runs instead, and the welcome
    // waits for the next ordinary start.
    // And not for someone whose settings are there but couldn't be made out: they've seen it.
    let welcome = writable && !app.settings.onboarded && first_command.is_none() && !background;
    APP.with(|a| *a.borrow_mut() = Some(app));

    // The news of this start, and the only one: another popup would take its place.
    let troubled = unread.is_some() || load_error.is_some();
    if let Some(e) = unread {
        with(|a| a.say_unread("Using defaults until it can be read.", &e));
    }
    if let Some(e) = load_error {
        toast::show("Settings file has an error", &format!("Using defaults until it\u{2019}s fixed. {e}"), None, None, toast::Click::Open(path));
    }
    // What went wrong last time comes first: it's said once, and nowhere else. Shortcuts that
    // are taken are said again at every start for as long as they are.
    if troubled {
        // Said so above. A crash is kept for the next start to tell.
    } else if super::crash::report_last_run() {
        // Said so: the other news can wait for a start that didn't follow a crash.
    } else if !failures.is_empty() {
        toast::show_for("Some shortcuts aren\u{2019}t available", &failures.join("; "), None, None, toast::Click::None, toast::ATTENTION_MS);
    } else if first_run && first_command.is_none() && !background && !welcome {
        let key = with(|a| hotkey::pretty(&a.settings.hotkeys.region)).unwrap_or_default();
        toast::show(&format!("{APP_NAME} is running"), &format!("Press {key} to capture. It lives in the menu bar."), None, None, toast::Click::None);
    }
    if welcome {
        welcome::open();
    }
    if let Some(c) = first_command {
        run(c);
    }
}

/// Prism is quitting: let go of what the system holds for it.
pub fn stop() {
    // Quitting doesn't close the window first, which is when it's otherwise saved.
    settings_win::finish_typing();
    overlay::close();
    release_all();
    toast::close();
    menubar::remove();
}

/// Whether Prism can quit this moment, with no capture still being copied, saved or read. From
/// here on nothing new is started.
pub fn ready_to_quit() -> bool {
    QUITTING.set(true);
    WAITED_ENOUGH.get() || UNDERWAY.load(Ordering::SeqCst) == 0
}

/// Call `then` once Prism can quit, or in five seconds if it still can't. It looks every
/// twentieth of a second, from a timer, so what's under way has the main thread to finish on.
pub fn when_ready_to_quit(looks: u32, then: impl FnOnce() + 'static) {
    if looks >= 100 {
        WAITED_ENOUGH.set(true);
    }
    if ready_to_quit() { then() } else { util::after(0.05, move || when_ready_to_quit(looks + 1, then)) }
}

fn quit() {
    when_ready_to_quit(0, || {
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            objc2_app_kit::NSApplication::sharedApplication(mtm).terminate(None);
        }
    });
}

/// The style and choices a capture opens with, from the settings.
fn overlay_options(s: &Settings, mode: Mode, preset: Option<IRect>) -> overlay::Options {
    overlay::Options {
        mode,
        magnifier: s.magnifier,
        capture_cursor: s.capture_cursor && mode != Mode::Text,
        style: s.starting_style(),
        palette: s.palette.clone(),
        enter: s.enter_action,
        finish_key: s.finish_key,
        quick_finish: s.quick_finish,
        auto_tool: s.auto_tool,
        tool_keys: s.tool_keys.clone(),
        toolbar_place: s.toolbar_place,
        smoothing: s.smoothing,
        live: s.live_capture,
        preset,
        // The overlay's panels are always dark.
        accent: system::accent(s.accent, true),
    }
}

/// The last region, if it's still on a display.
fn last_region(s: &Settings) -> Option<IRect> {
    let [x, y, w, h] = s.last_region?;
    let rect = IRect::new(x, y, w, h);
    let displays = capture::displays();
    let on = capture::display_of(&displays, rect)?;
    Some(rect.intersect(&on.pixels)).filter(|r| r.w >= 2 && r.h >= 2)
}

pub fn run(cmd: Command) {
    if QUITTING.get() {
        return;
    }
    with(|a| a.reload_if_changed());
    let Some(s) = with(|a| a.settings.clone()) else { return };
    if cmd.captures() && overlay::is_open() {
        // One capture at a time: the one that's open comes forward. Capturing the screen now
        // would only capture the overlay.
        overlay::bring_forward();
        return;
    }
    if cmd.captures() && !capture::has_permission() {
        // Nothing can be captured until the user allows it, which only they can do. Say so,
        // and take up the capture once they have.
        WAITING.set(Some(cmd));
        welcome::open_permission();
        return;
    }
    match cmd {
        Command::Region | Command::Text | Command::LastMarkup => {
            // The last region, if it's still on a display; otherwise this is an ordinary capture.
            let preset = if cmd == Command::LastMarkup { last_region(&s) } else { None };
            let mode = if cmd == Command::Text { Mode::Text } else { Mode::Capture };
            if mode == Mode::Text {
                super::ocr::warm_up();
            }
            toast::close();
            match overlay::open(&|| overlay_options(&s, mode, preset), finish) {
                Ok(()) => {}
                Err(capture::Error::NoPermission) => {
                    WAITING.set(Some(cmd));
                    welcome::open_permission();
                }
                Err(e) => could_not_capture(&e),
            }
        }
        Command::Screen => match capture::display_under_pointer() {
            Some(display) => capture_now(display.pixels, &s),
            None => could_not_capture(&capture::Error::NoDisplay),
        },
        Command::Last => match last_region(&s) {
            Some(rect) => capture_now(rect, &s),
            // Nothing captured yet, or it was on a display that's gone: choose one.
            None => run(Command::Region),
        },
        Command::Settings => settings_win::open(),
        Command::Welcome => welcome::open(),
        Command::Quit => quit(),
    }
}

/// Run `cmd` in a moment, once a menu or window that's closing is off the screen.
pub fn run_soon(cmd: Command) {
    util::after(0.18, move || run(cmd));
}

/// Screen Recording has just been allowed: carry on with the capture that was waiting for it.
pub fn permission_granted() {
    if let Some(cmd) = WAITING.take() {
        run_soon(cmd);
    }
}

fn could_not_capture(why: &capture::Error) {
    let body = match why {
        capture::Error::Failed(reason) => format!("{reason} Try again in a moment."),
        _ => "Try again in a moment.".to_string(),
    };
    toast::show("Couldn\u{2019}t capture the screen", &body, None, None, toast::Click::None);
}

/// Capture `rect` (desktop pixels) with no overlay, and copy or save it as Return would.
fn capture_now(rect: IRect, s: &Settings) {
    toast::close();
    match capture::grab(rect, s.capture_cursor) {
        Ok(img) => {
            let outcome = match s.enter_action {
                EnterAction::Copy => Outcome::Copy(img),
                EnterAction::Save => Outcome::Save(img),
                EnterAction::CopyAndSave => Outcome::CopyAndSave(img),
            };
            finish(Finished { outcome, tool: s.tool, style: s.style, screen_rect: Some(rect) });
        }
        Err(capture::Error::NoPermission) => welcome::open_permission(),
        Err(e) => could_not_capture(&e),
    }
}

/// Results from worker threads.
enum Job {
    /// Ready for the clipboard. The capture comes too: a clipboard that won't take it mustn't
    /// be the end of it.
    CopyReady { img: Image, png: Option<Vec<u8>>, tiff: Option<Vec<u8>>, thumb: Image, near: Option<IRect>, saved: Option<Result<Kept, String>> },
    /// Saved, or not: then the capture comes back with the reason, so it can still be saved
    /// somewhere else rather than being lost.
    Saved { result: Result<Kept, (String, Image)>, thumb: Image, near: Option<IRect> },
    Ocr { result: Result<String, String>, near: Option<IRect> },
    /// The worker panicked. The crash file has what happened.
    Crashed,
}

/// Where a capture was saved. `instead_of` is why that isn't where it was meant to go, when it
/// isn't.
#[derive(Debug, PartialEq)]
struct Kept {
    path: PathBuf,
    instead_of: Option<String>,
}

/// Where a capture is meant to be saved: a file the user chose, or a folder and the pattern for
/// a fresh name in it.
type SaveTo = Result<PathBuf, (PathBuf, String)>;

/// Inside Prism's own folder, the last place a capture is put when nowhere else will take it.
const UNSAVED_FOLDER: &str = "Unsaved captures";

/// The folders to fall back on when a capture can't be saved in `tried`: the folder macOS
/// keeps its own screenshots in, then one beside Prism's settings.
fn spare_dirs(tried: &Path) -> Vec<PathBuf> {
    [util::default_save_dir(), util::data_dir_path().join(UNSAVED_FOLDER)].into_iter().filter(|dir| dir != tried).collect()
}

/// Save a capture's PNG where it's meant to go. If that can't be done, it goes into the first
/// of `spares` that will take it, so that it's on the disk rather than held only by a popup that
/// fades. The answer then says why it isn't where it was meant to be.
fn save_or_keep(png: &[u8], size: (u32, u32), to: &SaveTo, spares: impl FnOnce() -> Vec<PathBuf>) -> Result<Kept, String> {
    let (first, base) = match to {
        Ok(path) => {
            // Replacing a file that's there only once the new one is whole.
            let written = util::write_atomic(path, png).map(|_| path.clone()).map_err(|e| format!("Can\u{2019}t write {}: {e}", util::tilde(path)));
            // In a spare folder it keeps the name the user gave it.
            (written, naming::sanitize_file_name(&path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()))
        }
        Err((dir, pattern)) => {
            let base = naming::format_name(pattern, util::now_stamp(), size.0, size.1);
            (write_into(dir, &base, png), base)
        }
    };
    let why = match first {
        Ok(path) => return Ok(Kept { path, instead_of: None }),
        Err(why) => why,
    };
    match spares().iter().find_map(|dir| write_into(dir, &base, png).ok()) {
        Some(path) => Ok(Kept { path, instead_of: Some(why) }),
        None => Err(why),
    }
}

/// Write a PNG into `dir`, which is made if it isn't there, under a name nothing there has yet.
fn write_into(dir: &Path, base: &str, png: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Can\u{2019}t create {}: {e}", util::tilde(dir)))?;
    write_new(dir, base, "png", png)
}

/// Write `bytes` to the first of `base.ext`, `base (2).ext`… that isn't there yet. A name is
/// claimed by creating its file, which only one taker can do, so two captures finishing in the
/// same second can't both settle on a name and one overwrite the other. When every name is
/// taken that's reported: nothing already in the folder is ever written over.
fn write_new(dir: &Path, base: &str, ext: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    for name in naming::candidates(base, ext) {
        let path = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                return match file.write_all(bytes) {
                    Ok(()) => Ok(path),
                    Err(e) => {
                        // Half a picture is no use: give the name back.
                        drop(file);
                        let _ = std::fs::remove_file(&path);
                        Err(format!("Can\u{2019}t write {}: {e}", util::tilde(&path)))
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("Can\u{2019}t write {}: {e}", util::tilde(&path))),
        }
    }
    Err(format!("{} already has {} files named \u{201C}{base}\u{201D}. Choose another folder or file name in Settings.", util::tilde(dir), naming::MAX_CANDIDATES))
}

fn spawn(f: impl FnOnce() -> Job + Send + 'static) {
    let underway = Underway::begin();
    let started = std::thread::Builder::new().name("shot-job".into()).spawn(move || {
        // A panic is in the crash file by now. Say so here, rather than never answering.
        let job = super::crash::guard(f).unwrap_or(Job::Crashed);
        util::on_main(move || {
            super::crash::guarded(move || job_done(job));
            drop(underway);
        });
    });
    if started.is_err() {
        toast::show("Couldn\u{2019}t finish the capture", "macOS wouldn\u{2019}t start the work. Try again.", None, None, toast::Click::None);
    }
}

/// The size of the thumbnail a popup shows, in pixels, big enough for a Retina display.
const THUMB: (u32, u32) = (192, 116);

/// How many pixels to a point where a capture was taken: what its PNG and TIFF are marked with.
fn scale_near(near: Option<IRect>) -> f32 {
    let displays = capture::displays();
    near.and_then(|r| capture::display_of(&displays, r)).or(displays.first()).map_or(1.0, |d| d.scale)
}

/// A capture's PNG, marked with the density of the display it came from.
fn encode(img: &Image, scale: f32) -> Result<Vec<u8>, String> {
    prism_core::image::encode_png(img).map(|png| pixels::png_at_scale(png, scale))
}

/// Save `img` on a worker: to the file the user chose, or into the folder under a fresh name.
/// If that can't be done it's saved in a spare folder instead. Only if nowhere takes it does
/// the capture come back, with the reason.
fn save_job(img: Image, to: SaveTo, near: Option<IRect>) {
    let scale = scale_near(near);
    spawn(move || {
        let thumb = pixels::thumbnail(&img, THUMB.0, THUMB.1);
        let tried = match &to {
            Ok(path) => path.parent().map(Path::to_path_buf).unwrap_or_default(),
            Err((dir, _)) => dir.clone(),
        };
        let result = encode(&img, scale).and_then(|png| save_or_keep(&png, (img.w, img.h), &to, || spare_dirs(&tried)));
        Job::Saved { result: result.map_err(|e| (e, img)), thumb, near }
    });
}

/// Where the Save As panel starts, and the name it suggests, for a capture of this size.
pub fn save_as_suggestion(w: u32, h: u32) -> (PathBuf, String) {
    let pattern = with(|a| a.settings.file_name.clone()).unwrap_or_else(|| Settings::default().file_name);
    (current_save_dir(), naming::format_name(&pattern, util::now_stamp(), w, h))
}

/// A capture that couldn't be saved where it was meant to go: ask where to put it instead. The
/// popup that says it couldn't be saved does this when clicked. Cancelling keeps the offer up.
pub fn save_elsewhere(img: std::rc::Rc<Image>, near: Option<IRect>) {
    let (dir, name) = save_as_suggestion(img.w, img.h);
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        // A panel belongs to the app in front.
        #[allow(deprecated)]
        objc2_app_kit::NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    }
    match system::save_panel(None, &dir, &name) {
        Some(path) => {
            let img = std::rc::Rc::try_unwrap(img).unwrap_or_else(|shared| (*shared).clone());
            save_job(img, Ok(path), near);
        }
        None => offer_to_save_elsewhere("Not saved yet \u{00B7} click to choose where", "The capture is kept while this is showing.", img, near),
    }
}

fn offer_to_save_elsewhere(title: &str, body: &str, img: std::rc::Rc<Image>, near: Option<IRect>) {
    if QUITTING.get() {
        // Nobody will be here to choose: keep it where it can be found.
        let pattern = with(|a| a.settings.file_name.clone()).unwrap_or_else(|| Settings::default().file_name);
        let folder = util::data_dir_path().join(UNSAVED_FOLDER);
        let kept = encode(&img, scale_near(near)).and_then(|png| save_or_keep(&png, (img.w, img.h), &Err((folder, pattern)), Vec::new));
        util::log(&format!("kept as Prism quit: {kept:?}"));
        return;
    }
    let thumb = pixels::thumbnail(&img, THUMB.0, THUMB.1);
    toast::show_for(title, body, Some(&thumb), near, toast::Click::SaveElsewhere(img, near), toast::ATTENTION_MS);
}

/// The capture is over, and the overlay is off the screen: copy, save or read it, as it ended.
fn finish(done: Finished) {
    // Remember where a capture was taken, for capturing the same region again.
    let region = done.screen_rect.filter(|_| !matches!(done.outcome, Outcome::Cancel | Outcome::Color(_))).map(|r| [r.x, r.y, r.w, r.h]);
    let Some((dir, pattern, save_copies)) = with(|a| {
        // The file may have been edited while the overlay was up.
        a.reload_if_changed();
        let new_region = region.is_some() && a.settings.last_region != region;
        if a.settings.style != done.style || a.settings.tool != done.tool || new_region {
            a.settings.style = done.style;
            a.settings.tool = done.tool;
            if new_region {
                a.settings.last_region = region;
            }
            a.save_quietly();
        }
        (a.save_dir(), a.settings.file_name.clone(), a.settings.save_copies)
    }) else {
        return;
    };
    let near = done.screen_rect;
    match done.outcome {
        Outcome::Cancel => {}
        Outcome::Copy(img) => copy_job(img, save_copies, dir, pattern, near),
        Outcome::CopyAndSave(img) => copy_job(img, true, dir, pattern, near),
        Outcome::Save(img) => save_job(img, Err((dir, pattern)), near),
        Outcome::SaveTo(img, path) => save_job(img, Ok(path), near),
        Outcome::Ocr(img) => {
            // Usually over in a blink. When it isn't (the first read after a new version takes
            // seconds), say that it's under way rather than leave nothing on the screen.
            let reading = READING.get() + 1;
            READING.set(reading);
            util::after(1.0, move || {
                if READING.get() == reading {
                    toast::show_for("Reading the text\u{2026}", "The first time takes a little longer.", None, near, toast::Click::None, toast::ATTENTION_MS);
                }
            });
            spawn(move || Job::Ocr { result: super::ocr::recognize(&img), near });
        }
        Outcome::Color(c) => {
            let hex = format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b);
            clipboard::set_text(&hex);
            notify(&format!("Copied {hex}"), &format!("rgb({}, {}, {})", c.r, c.g, c.b), None, near, toast::Click::None);
        }
    }
}

/// Encode once on a worker; the PNG goes on the clipboard and, if asked, to a file.
fn copy_job(img: Image, save: bool, dir: PathBuf, pattern: String, near: Option<IRect>) {
    let scale = scale_near(near);
    spawn(move || {
        let png = encode(&img, scale);
        let saved = save.then(|| match &png {
            Ok(png) => save_or_keep(png, (img.w, img.h), &Err((dir.clone(), pattern)), || spare_dirs(&dir)),
            Err(e) => Err(e.clone()),
        });
        let tiff = pixels::tiff(&img, scale);
        let thumb = pixels::thumbnail(&img, THUMB.0, THUMB.1);
        Job::CopyReady { img, png: png.ok(), tiff, thumb, near, saved }
    });
}

fn notify(title: &str, body: &str, thumb: Option<&Image>, near: Option<IRect>, click: toast::Click) {
    if with(|a| a.settings.notify).unwrap_or(true) {
        toast::show(title, body, thumb, near, click);
    }
}

/// Say that a capture was saved, but not where it was meant to go, and why. Shown whatever
/// Settings says about popups, and for longer: the capture isn't where it will be looked for.
fn saved_elsewhere(title: &str, why: &str, path: PathBuf, thumb: &Image, near: Option<IRect>) {
    let folder = path.parent().map(util::tilde).unwrap_or_default();
    toast::show_for(title, &format!("{why} It\u{2019}s in {folder} instead."), Some(thumb), near, toast::Click::Reveal(path), toast::ATTENTION_MS);
}

fn job_done(job: Job) {
    if matches!(job, Job::Ocr { .. } | Job::Crashed) {
        // Whatever was being read has been: the note that it's under way isn't wanted now.
        READING.set(READING.get() + 1);
    }
    match job {
        Job::CopyReady { img, png, tiff, thumb, near, saved } => {
            let ok = clipboard::set_image(png.as_deref(), tiff.as_deref());
            match (ok, saved) {
                (false, None) => {
                    let body = "The clipboard wouldn\u{2019}t take the picture.";
                    offer_to_save_elsewhere("Couldn\u{2019}t copy \u{00B7} click to save it instead", body, std::rc::Rc::new(img), near)
                }
                (false, Some(Err(e))) => offer_to_save_elsewhere("Couldn\u{2019}t copy or save \u{00B7} click to choose where", &e, std::rc::Rc::new(img), near),
                (false, Some(Ok(Kept { path, instead_of }))) => {
                    let why = instead_of.unwrap_or_else(|| "The clipboard wouldn\u{2019}t take the picture.".to_string());
                    let body = format!("{why} It\u{2019}s in {}.", util::tilde(&path));
                    toast::show_for("Saved, but not copied \u{00B7} click to show", &body, Some(&thumb), near, toast::Click::Reveal(path), toast::ATTENTION_MS);
                }
                (true, Some(Ok(Kept { path, instead_of: None }))) => {
                    notify("Copied and saved \u{00B7} click to show", &file_label(&path), Some(&thumb), near, toast::Click::Reveal(path))
                }
                (true, Some(Ok(Kept { path, instead_of: Some(why) }))) => {
                    saved_elsewhere("Copied, and saved somewhere else \u{00B7} click to show", &why, path, &thumb, near)
                }
                (true, Some(Err(e))) => toast::show("Copied, but not saved", &e, Some(&thumb), near, toast::Click::None),
                (true, None) => notify("Copied to clipboard", "Paste it anywhere with \u{2318}V", Some(&thumb), near, toast::Click::None),
            }
        }
        Job::Saved { result: Ok(Kept { path, instead_of: None }), thumb, near } => {
            notify("Saved \u{00B7} click to show", &file_label(&path), Some(&thumb), near, toast::Click::Reveal(path));
        }
        Job::Saved { result: Ok(Kept { path, instead_of: Some(why) }), thumb, near } => {
            saved_elsewhere("Saved somewhere else \u{00B7} click to show", &why, path, &thumb, near);
        }
        Job::Saved { result: Err((e, img)), thumb, near } => {
            // Nowhere would take it, the spare folders included. It's held by the popup for as
            // long as that shows, and a click saves it somewhere of the user's choosing.
            drop(thumb);
            offer_to_save_elsewhere("Couldn\u{2019}t save \u{00B7} click to choose where", &e, std::rc::Rc::new(img), near);
        }
        Job::Crashed => super::crash::report("The capture"),
        Job::Ocr { result: Ok(text), near } if text.trim().is_empty() => {
            toast::show("No text found", "Try a larger selection, or text with more contrast.", None, near, toast::Click::None);
        }
        Job::Ocr { result: Ok(text), near } => {
            if clipboard::set_text(&text) {
                let lines = text.lines().count();
                let title = if lines == 1 { "Copied text".to_string() } else { format!("Copied {lines} lines of text") };
                notify(&title, &text, None, near, toast::Click::None);
            } else {
                toast::show("Couldn\u{2019}t copy", "The clipboard wouldn\u{2019}t take the text. Try again.", None, near, toast::Click::None);
            }
        }
        Job::Ocr { result: Err(e), near } => toast::show("Couldn\u{2019}t read text", &e, None, near, toast::Click::None),
    }
}

fn file_label(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The folder captures are saved in, opened in Finder. It's made if it isn't there yet.
pub fn open_save_folder() {
    let dir = current_save_dir();
    let _ = std::fs::create_dir_all(&dir);
    util::open_path(&dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of this test's own, emptied first and removed when the test is done.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("prism-app-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const PNG: &[u8] = b"not really a picture";

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_name_that_is_taken_is_never_written_over() {
        let folder = Folder::new("names");
        let first = write_new(&folder.0, "Shot", "png", b"first").unwrap();
        let second = write_new(&folder.0, "Shot", "png", b"second").unwrap();
        assert_ne!(first, second);
        assert_eq!(files_in(&folder.0), ["Shot (2).png", "Shot.png"]);
        assert_eq!(std::fs::read(&first).unwrap(), b"first");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        // A gap left by a deleted file is filled, and still nothing is written over.
        std::fs::remove_file(&first).unwrap();
        assert_eq!(write_new(&folder.0, "Shot", "png", b"third").unwrap(), first);
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
    }

    #[test]
    fn a_capture_is_saved_where_it_is_meant_to_go() {
        let folder = Folder::new("meant");
        let never = || -> Vec<PathBuf> { panic!("the spare folders aren't looked up when the save works") };
        let kept = save_or_keep(PNG, (640, 480), &Err((folder.0.join("made on the way"), "Shot {w}x{h}".into())), never).unwrap();
        assert_eq!(kept, Kept { path: folder.0.join("made on the way").join("Shot 640x480.png"), instead_of: None });
        assert_eq!(std::fs::read(&kept.path).unwrap(), PNG);
        // A file the user chose is replaced, as they were asked.
        let chosen = folder.0.join("chosen.png");
        std::fs::write(&chosen, b"older").unwrap();
        let kept = save_or_keep(PNG, (1, 1), &Ok(chosen.clone()), Vec::new).unwrap();
        assert_eq!(kept, Kept { path: chosen.clone(), instead_of: None });
        assert_eq!(std::fs::read(&chosen).unwrap(), PNG);
    }

    #[test]
    fn a_capture_that_cannot_go_where_it_is_meant_to_is_kept_in_a_spare_folder() {
        let folder = Folder::new("spare");
        // A file where the folder should be: nothing can be saved "inside" it.
        let blocked = folder.0.join("not a folder");
        std::fs::write(&blocked, b"in the way").unwrap();
        let spare = folder.0.join("spare");
        // The first spare is no better, so the second is used.
        let kept = save_or_keep(PNG, (640, 480), &Err((blocked.clone(), "Shot".into())), || vec![blocked.join("deeper"), spare.clone()]).unwrap();
        assert_eq!(kept.path, spare.join("Shot.png"));
        assert!(kept.instead_of.as_deref().is_some_and(|why| why.contains("not a folder")), "{:?}", kept.instead_of);
        assert_eq!(std::fs::read(&kept.path).unwrap(), PNG);
        // The same for a file the user chose, which keeps the name they gave it.
        let kept = save_or_keep(PNG, (1, 1), &Ok(blocked.join("Diagram.png")), || vec![spare.clone()]).unwrap();
        assert_eq!(kept.path, spare.join("Diagram.png"));
        assert!(kept.instead_of.is_some());
        // With nowhere at all to put it, the reason it couldn't go where it was meant to comes back.
        let lost = save_or_keep(PNG, (1, 1), &Err((blocked.clone(), "Shot".into())), || vec![blocked.join("deeper")]);
        assert!(lost.is_err_and(|why| why.contains("not a folder")));
        assert_eq!(std::fs::read(&blocked).unwrap(), b"in the way", "what was in the way is left alone");
    }

    #[test]
    fn the_folder_that_failed_is_not_tried_again_as_a_spare() {
        let spares = spare_dirs(&util::default_save_dir());
        assert!(!spares.contains(&util::default_save_dir()));
        assert!(spares.iter().any(|dir| dir.ends_with(UNSAVED_FOLDER)));
        assert_eq!(spare_dirs(Path::new("/Volumes/somewhere else")).len(), 2);
    }

    #[test]
    fn a_new_settings_file_has_mac_shortcuts() {
        let Loaded::Missing(s) = load_settings(None) else { panic!("no file yet") };
        assert_eq!(s.hotkeys.region, "Cmd+Shift+2");
        assert!(!s.onboarded, "someone new gets the welcome");
        // Every default is a shortcut a Mac keyboard can make.
        for keys in [&s.hotkeys.region, &s.hotkeys.screen, &s.hotkeys.text, &s.hotkeys.last, &s.hotkeys.last_markup] {
            assert!(hotkey::parse(keys).is_ok_and(|chord| chord.is_some()), "{keys}");
        }
        // It reads back as itself.
        assert_eq!(load_settings(Some(&s.to_json())), Loaded::Ok(Settings { onboarded: false, ..s }));
    }

    #[test]
    fn a_shortcut_the_file_leaves_out_is_the_mac_one() {
        let Loaded::Ok(s) = load_settings(Some(r#"{"magnifier": false, "hotkeys": {"text": "Cmd+Shift+7", "last": ""}}"#)) else { panic!() };
        assert!(!s.magnifier);
        assert_eq!(s.hotkeys.text, "Cmd+Shift+7", "what the file says stands");
        assert_eq!(s.hotkeys.last, "", "and so does a shortcut turned off");
        assert_eq!((s.hotkeys.region.as_str(), s.hotkeys.screen.as_str()), ("Cmd+Shift+2", "Cmd+Shift+1"), "not Windows' Print Screen");
        let Loaded::Ok(s) = load_settings(Some("{}")) else { panic!() };
        assert_eq!(s.hotkeys.last_markup, "Ctrl+Alt+Shift+O");
        // A file with an error in it is reported, with Mac defaults to go on with.
        let Loaded::Invalid(s, _) = load_settings(Some("{ nope")) else { panic!() };
        assert_eq!(s.hotkeys.region, "Cmd+Shift+2");
    }

    #[test]
    fn commands_read_back_from_their_names() {
        for cmd in [Command::Region, Command::Screen, Command::Text, Command::Last, Command::LastMarkup, Command::Settings, Command::Welcome, Command::Quit] {
            assert_eq!(Command::parse(&format!("--{}", cmd.as_str())), Some(cmd));
        }
        assert_eq!(Command::parse("--background"), None);
        assert_eq!(Command::parse("--update"), None, "there is no updater on the Mac yet");
    }
}
