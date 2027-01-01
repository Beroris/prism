//! The resident part: it owns the tray icon and the shortcuts, opens the overlay, and finishes
//! captures (clipboard, files, OCR) once the overlay is gone.
//!
//! Idle cost is one thread blocked in GLib's main loop. Capturing without an overlay,
//! encoding, saving and OCR run on short-lived worker threads that hand their result back here.

use super::hotkey::{self, Shortcuts};
use super::util::{self, APP_NAME};
use super::{capture, clipboard, crash, ipc, look, notify, ocr, overlay, portal, settings_ui, tray};
use prism_core::settings::{EnterAction, Loaded, QuickFinish, Settings};
use prism_core::{IRect, Image, naming};
use prism_overlay::{Finished, Mode, Options, Outcome};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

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
}

/// The commands the shortcuts run, in the order of `hotkey::IDS`.
const SHORTCUT_COMMANDS: [Command; hotkey::SLOTS] = [Command::Region, Command::Screen, Command::Text, Command::Last, Command::LastMarkup];

struct App {
    settings: Settings,
    path: PathBuf,
    mtime: Option<SystemTime>,
    /// False when the file on disk didn't parse or couldn't be read: we never overwrite what the
    /// user wrote.
    writable: bool,
    /// The file is there but couldn't be read, so it's tried again until it can be.
    unread: bool,
    main_loop: glib::MainLoop,
    shortcuts: Rc<Shortcuts>,
    tray: Option<tray::Tray>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// Settings is listening for a new shortcut, so Prism's own are let go until it's done.
    /// Otherwise pressing one there would start a capture.
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    /// How many times they've been let go, to tell one pause from the next.
    static PAUSES: Cell<u32> = const { Cell::new(0) };
    /// The last capture asked for, to go on with once the desktop allows it.
    static TRIED: Cell<Option<Command>> = const { Cell::new(None) };
    /// Prism is on its way out: it finishes what it's saving and starts nothing new.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
    /// A notification says where a capture went as Prism quit, so it's left up.
    static KEPT_ON_QUITTING: Cell<bool> = const { Cell::new(false) };
    /// Takes down the overlay's file chooser and goes back to the capture, while one is up.
    static CHOOSER: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    /// The notification about the settings file not being writable has been shown since it
    /// last saved.
    static SAVE_FAILURE_SHOWN: Cell<bool> = const { Cell::new(false) };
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

/// Run a piece of work on the main loop. A panic in it loses that piece of work and nothing
/// else: see `crash`.
fn guarded(work: impl FnOnce()) {
    if crash::guard(work).is_none() {
        crash::report_caught();
    }
}

/// Hand a piece of work to the main loop, from any thread.
fn on_main(work: impl FnOnce() + Send + 'static) {
    glib::idle_add_once(move || guarded(work));
}

/// What someone new starts with. The shortcuts differ from the ones in `prism-core`, which are
/// chosen for Windows: Print Screen with Shift or Ctrl is the desktop's own screenshot key on
/// GNOME, KDE and most others, and Prism mustn't fight it.
pub fn first_settings() -> Settings {
    let mut settings = Settings::default();
    settings.hotkeys.region = "Ctrl+Alt+S".into();
    settings.hotkeys.screen = "Ctrl+Alt+Shift+S".into();
    settings.hotkeys.text = "Ctrl+Alt+Shift+T".into();
    settings.hotkeys.last = "Ctrl+Alt+O".into();
    settings.hotkeys.last_markup = "Ctrl+Alt+Shift+O".into();
    settings
}

/// The shortcuts in the settings, in the order of `hotkey::IDS`.
fn keys(s: &Settings) -> [String; hotkey::SLOTS] {
    let h = &s.hotkeys;
    [h.region.clone(), h.screen.clone(), h.text.clone(), h.last.clone(), h.last_markup.clone()]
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

impl Saved {
    fn as_str(self) -> &'static str {
        match self {
            Saved::Yes => "yes",
            Saved::FileHasError => "file_has_error",
            Saved::CouldNotRead => "could_not_read",
            Saved::CouldNotWrite => "could_not_write",
        }
    }
}

/// How often a settings file that couldn't be read is tried again.
const UNREAD_EVERY: Duration = Duration::from_secs(3);

impl App {
    /// Write the settings file, all of it or none of it.
    fn save_settings(&mut self) -> Saved {
        if !self.writable {
            return if self.unread { Saved::CouldNotRead } else { Saved::FileHasError };
        }
        // Changed since it was read, perhaps into something that can't be made out. Then it's
        // left alone too, and `reload_if_changed` says so when it next looks.
        if mtime(&self.path) != self.mtime {
            match Settings::read(&self.path, 1, Settings::load) {
                Loaded::Invalid(..) => return Saved::FileHasError,
                Loaded::Unreadable(..) => return Saved::CouldNotRead,
                Loaded::Ok(_) | Loaded::Missing(_) => {}
            }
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

    /// Save after something Prism itself changed: the last tool, the last region. There's no
    /// window to say it in, so a failure gets a notification, once: every capture would
    /// otherwise bring it up again.
    fn save_quietly(&mut self) {
        let saved = self.save_settings();
        if saved == Saved::CouldNotWrite && !SAVE_FAILURE_SHOWN.replace(true) {
            notify::show(
                "Couldn't save your settings",
                &format!("{APP_NAME} can't write to {}. Changes last until it quits.", self.path.display()),
                None,
                notify::Click::Reveal(self.path.clone()),
                true,
            );
        } else if saved == Saved::Yes {
            SAVE_FAILURE_SHOWN.set(false);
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
        match Settings::read(&self.path, if was_unread { 1 } else { 4 }, Settings::load) {
            Loaded::Ok(s) => {
                self.settings = s;
                self.writable = true;
                let _ = self.register_hotkeys();
                self.refresh_tray();
            }
            // Deleted since: there's nothing of the user's left to overwrite.
            Loaded::Missing(_) => self.writable = true,
            Loaded::Invalid(_, err) => {
                self.writable = false;
                notify::show("Settings file has an error", &err, None, notify::Click::Open(self.path.clone()), true);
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
        notify::show("Couldn't read your settings file", &format!("{meanwhile} {why}"), None, notify::Click::Reveal(self.path.clone()), true);
        glib::timeout_add_local(UNREAD_EVERY, || {
            let unread = with(|a| {
                if a.unread {
                    a.reload_if_changed();
                }
                a.unread
            });
            if unread == Some(true) { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }

    /// Register all shortcuts; returns the ones that failed, by their place in `hotkey::IDS`.
    /// Does nothing while Settings is recording a shortcut: they're registered when it's done.
    fn register_hotkeys(&self) -> Vec<(usize, String)> {
        if PAUSED.get() {
            return Vec::new();
        }
        self.shortcuts.set(&keys(&self.settings))
    }

    fn save_dir(&self) -> PathBuf {
        if self.settings.save_dir.trim().is_empty() { util::default_save_dir() } else { util::typed_folder(&self.settings.save_dir) }
    }

    /// The keys to show beside the tray menu's first three entries. On the portal they're the
    /// desktop's to choose, so what it says is shown, not what the settings suggested.
    fn menu_keys(&self) -> [String; 3] {
        let status = self.shortcuts.status();
        let shown = |slot: usize| match self.shortcuts.how() {
            hotkey::How::X11 => keys(&self.settings)[slot].trim().to_string(),
            hotkey::How::Portal => status.bound.get(slot).cloned().unwrap_or_default(),
            hotkey::How::Unavailable => String::new(),
        };
        [shown(0), shown(1), shown(2)]
    }

    fn refresh_tray(&self) {
        if let Some(tray) = &self.tray {
            let keys = self.menu_keys();
            tray.update(&tray_tip(&keys[0]), keys);
        }
    }
}

fn tray_tip(region_key: &str) -> String {
    if region_key.is_empty() { APP_NAME.to_string() } else { format!("{APP_NAME} ({region_key})") }
}

/// How a change from Settings went.
#[derive(Debug, Default)]
pub struct Applied {
    /// Whether the change reached the settings file.
    pub saved: Saved,
    /// Shortcuts that couldn't be registered, by their place in `hotkey::IDS`.
    pub hotkey_problems: Vec<(usize, String)>,
}

/// Make one change from Settings, save it, and put it into effect. Shortcuts are registered
/// again only if they changed.
pub fn update_settings(change: impl FnOnce(&mut Settings)) -> Applied {
    let Some((saved, keys_changed)) = with(|a| {
        // First what the file says now: the change is made to that, not to what it used to say.
        a.reload_if_changed();
        let before = a.settings.clone();
        change(&mut a.settings);
        let saved = a.save_settings();
        (saved, before.hotkeys != a.settings.hotkeys)
    }) else {
        return Applied { saved: Saved::CouldNotWrite, ..Applied::default() };
    };
    let hotkey_problems = if keys_changed { with(|a| a.register_hotkeys()).unwrap_or_default() } else { Vec::new() };
    with(|a| a.refresh_tray());
    Applied { saved, hotkey_problems }
}

/// The longest Settings keeps the shortcuts. It says when it's done with them, unless it was
/// stopped before it could.
const LONGEST_PAUSE: Duration = Duration::from_secs(60);

/// Let go of Prism's shortcuts while Settings records a new one (`true`), and take them back
/// afterwards (`false`).
pub fn pause_shortcuts(paused: bool) {
    PAUSED.set(paused);
    if paused {
        let this = PAUSES.get() + 1;
        PAUSES.set(this);
        glib::timeout_add_local_once(LONGEST_PAUSE, move || {
            if PAUSED.get() && PAUSES.get() == this {
                guarded(|| pause_shortcuts(false));
            }
        });
    }
    with(|a| {
        if paused {
            a.shortcuts.release();
        } else {
            let _ = a.register_hotkeys();
        }
    });
}

/// Where captures are saved now.
pub fn current_save_dir() -> PathBuf {
    with(|a| a.save_dir()).unwrap_or_else(util::default_save_dir)
}

/// Set up state, the tray icon and the shortcuts, then run until Prism is quit. `first_command`
/// runs once everything is ready.
pub fn start(listener: std::os::unix::net::UnixListener, first_command: Option<Command>, token: Option<String>, background: bool) {
    let main_loop = glib::MainLoop::new(None, false);
    // Before anything else is asked of a portal: it's how the desktop learns this is Prism.
    hotkey::register_with_portals();
    let path = util::settings_path();
    let mut unread = None;
    let (settings, first_run, writable, load_error) = match Settings::read(&path, 10, Settings::load) {
        Loaded::Ok(s) => (s, false, true, None),
        Loaded::Missing(_) => (first_settings(), true, true, None),
        Loaded::Invalid(_, e) => (first_settings(), false, false, Some(e)),
        Loaded::Unreadable(_, e) => {
            unread = Some(e);
            (first_settings(), false, false, None)
        }
    };
    let shortcuts = Rc::new(Shortcuts::new(
        |slot| on_main(move || run_soon(SHORTCUT_COMMANDS[slot])),
        || {
            glib::idle_add_local_once(|| {
                with(|a| a.refresh_tray());
            });
        },
    ));
    let mut app = App { settings, path: path.clone(), mtime: mtime(&path), writable, unread: unread.is_some(), main_loop: main_loop.clone(), shortcuts, tray: None };
    if first_run {
        app.save_quietly();
    }
    let menu_keys = app.menu_keys();
    app.tray = tray::add(&tray_tip(&menu_keys[0]), menu_keys, |choice| guarded(|| on_tray(choice)));
    let failures = app.register_hotkeys();
    // Someone new gets the welcome. A command from a launcher runs instead, and the welcome
    // waits for the next ordinary start.
    // And not for someone whose settings are there but couldn't be made out: they've seen it.
    let welcome = writable && !app.settings.onboarded && first_command.is_none();
    APP.with(|a| *a.borrow_mut() = Some(app));
    let _ = background;

    if let Some(e) = unread {
        with(|a| a.say_unread("Using defaults until it can be read.", &e));
    }
    if let Some(e) = load_error {
        notify::show("Settings file has an error", &format!("Using defaults until it's fixed. {e}"), None, notify::Click::Open(path), true);
    }
    // What went wrong last time comes first: it's said once, and nowhere else. Shortcuts that
    // are taken are said again at every start for as long as they are.
    if crash::report_last_run() {
        // Said so: the other news can wait for a start that didn't follow a crash.
    } else if !failures.is_empty() {
        let failures: Vec<String> = failures.into_iter().map(|(_, message)| message).collect();
        notify::show("Some shortcuts aren't available", &failures.join("; "), None, notify::Click::None, true);
    }

    ipc::serve(listener, |line, reply| on_main(move || on_line(&line, reply)));
    // Ctrl+C in a terminal, and the session ending, are ordinary ways out.
    for signal in [1, 2, 15] {
        let main_loop = main_loop.clone();
        glib::unix_signal_add_local(signal, move || {
            main_loop.quit();
            glib::ControlFlow::Break
        });
    }
    if welcome {
        settings_ui::open(settings_ui::Page::Welcome, None);
    }
    if let Some(command) = first_command {
        glib::idle_add_local_once(move || guarded(|| run(command, token)));
    }

    main_loop.run();

    // On the way out: nothing of Prism's is left on the desktop.
    QUITTING.set(true);
    overlay::close();
    settings_ui::close();
    finish_captures(&main_loop.context());
    if let Some(app) = APP.with(|a| a.borrow_mut().take()) {
        app.shortcuts.release();
        if let Some(tray) = app.tray {
            tray.remove();
        }
    }
    if !KEPT_ON_QUITTING.get() {
        notify::close();
    }
    ipc::close();
}

/// See the captures still under way through to the end, for up to five seconds: quitting
/// straight after a capture mustn't lose it.
fn finish_captures(context: &glib::MainContext) {
    let until = Instant::now() + Duration::from_secs(5);
    while UNDERWAY.load(Ordering::SeqCst) > 0 && Instant::now() < until {
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A line from a second start, or from Settings: a command, or a question. Answered at once,
/// so whoever asked isn't kept waiting for a capture to finish.
fn on_line(line: &str, reply: ipc::Reply) {
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    match word {
        "get" => reply.send(&snapshot()),
        "apply" => reply.send(&apply(rest)),
        "status" => reply.send(&status().to_string()),
        "pause" | "resume" => {
            pause_shortcuts(word == "pause");
            reply.send("ok");
        }
        "configure-shortcuts" => {
            let opened = with(|a| a.shortcuts.configure()).unwrap_or(false);
            reply.send(if opened { "ok" } else { "no" });
        }
        "allowed" => reply.send(capture::allowed_by_gnome().as_str()),
        "allow-screenshots" => ask_to_be_allowed(reply, rest == "capture"),
        "onboarded" => {
            with(|a| {
                a.reload_if_changed();
                if !a.settings.onboarded {
                    a.settings.onboarded = true;
                    a.save_quietly();
                }
            });
            reply.send("ok");
        }
        _ => match Command::parse(word) {
            Some(command) => {
                reply.send("ok");
                // A start from a launcher or a desktop shortcut comes with leave to take the
                // keyboard, which it passes on.
                let token = rest.strip_prefix("token=").filter(|token| !token.is_empty()).map(str::to_string);
                run(command, token);
            }
            None => reply.send("unknown"),
        },
    }
}

/// Have the desktop ask whether Prism may take screenshots, for a window that's in front now.
/// Answers "ok", or "no" and what to tell the user. `go_on` is whether to make the capture that
/// was asked for and refused, once that window has closed.
fn ask_to_be_allowed(reply: ipc::Reply, go_on: bool) {
    let then = TRIED.get().filter(|_| go_on);
    // The question can stay up for as long as someone takes to read it.
    let started = std::thread::Builder::new().name("prism-allow".into()).spawn(move || match capture::ask_to_be_allowed() {
        Ok(()) => {
            reply.send("ok");
            if let Some(cmd) = then {
                std::thread::sleep(Duration::from_millis(600));
                on_main(move || run(cmd, None));
            }
        }
        Err(why) => reply.send(&format!("no {why}")),
    });
    if let Err(e) = started {
        util::log(&format!("couldn't ask to take screenshots: {e}"));
    }
}

/// What Settings shows about the shortcuts and the tray, as JSON.
fn status() -> serde_json::Value {
    with(|a| {
        let status = a.shortcuts.status();
        serde_json::json!({ "how": status.how, "bound": status.bound, "note": status.note, "tray": a.tray.is_some() })
    })
    .unwrap_or_default()
}

/// The settings as they are now, with [`status`], on one line.
fn snapshot() -> String {
    with(|a| a.reload_if_changed());
    let (settings, from_file) = with(|a| (serde_json::to_value(&a.settings).unwrap_or_default(), a.writable)).unwrap_or_default();
    serde_json::json!({ "settings": settings, "from_file": from_file, "status": status(), "path": util::settings_path().display().to_string() }).to_string()
}

/// Take the settings as Settings has them now. What only a capture changes (the last tool,
/// style and region) stays as the resident has it: Settings never edits those, and a capture
/// may have finished since it read them.
fn apply(json: &str) -> String {
    let Loaded::Ok(new) = Settings::load(Some(json)) else {
        return serde_json::json!({ "saved": Saved::CouldNotWrite.as_str(), "hotkey_problems": [], "status": status() }).to_string();
    };
    // Settings had defaults when it sent these, and the file has been read since: they'd go over
    // what it says.
    let guessed = serde_json::from_str::<serde_json::Value>(json).is_ok_and(|v| v["from_file"] == false);
    if guessed && with(|a| {
        a.reload_if_changed();
        a.writable
    }) == Some(true)
    {
        return serde_json::json!({ "saved": "read_since", "hotkey_problems": [], "status": status() }).to_string();
    }
    let applied = update_settings(|s| {
        let (tool, style, last_region) = (s.tool, s.style, s.last_region);
        *s = new;
        (s.tool, s.style, s.last_region) = (tool, style, last_region);
    });
    serde_json::json!({ "saved": applied.saved.as_str(), "hotkey_problems": applied.hotkey_problems, "status": status() }).to_string()
}

/// Why this session can't keep the screen running under the overlay, if it can't.
pub fn live_capture_unavailable() -> Option<&'static str> {
    overlay::live_unavailable()
}

/// Whether capturing the screen means asking which one. The session doesn't say which monitor
/// the pointer is on, so with more than one there's no telling which is meant: the overlay opens
/// and a click takes the monitor it's on.
fn has_to_ask_which_screen() -> bool {
    !capture::knows_pointer() && capture::monitors().len() > 1
}

pub fn run(cmd: Command, token: Option<String>) {
    if QUITTING.get() {
        return;
    }
    with(|a| a.reload_if_changed());
    let Some(s) = with(|a| a.settings.clone()) else { return };
    if matches!(cmd, Command::Region | Command::Screen | Command::Text | Command::Last | Command::LastMarkup) {
        TRIED.set(Some(cmd));
    }
    match cmd {
        Command::Screen if !has_to_ask_which_screen() => capture_now(Area::Screen, &s),
        Command::Region | Command::Screen | Command::Text | Command::LastMarkup => {
            if overlay::is_open() {
                // One capture at a time. If it's off the screen for its file chooser, bring it
                // back: the chooser may be behind something, or gone without an answer.
                if let Some(back) = CHOOSER.take() {
                    back();
                }
                return;
            }
            // The last region, if it's still on a screen; otherwise this is an ordinary capture.
            let preset = (cmd == Command::LastMarkup).then_some(s.last_region).flatten().and_then(still_on_screen);
            notify::close();
            let opts = Options {
                mode: if cmd == Command::Text { Mode::Text } else { Mode::Capture },
                magnifier: s.magnifier,
                capture_cursor: s.capture_cursor && cmd != Command::Text,
                style: s.starting_style(),
                palette: s.palette.clone(),
                enter: s.enter_action,
                finish_key: s.finish_key,
                // Asked only which screen, the answer is all there is to it.
                quick_finish: if cmd == Command::Screen { QuickFinish::Always } else { s.quick_finish },
                auto_tool: s.auto_tool,
                tool_keys: s.tool_keys.clone(),
                toolbar_place: s.toolbar_place,
                smoothing: s.smoothing,
                live: s.live_capture && overlay::live_unavailable().is_none(),
                preset,
                // The overlay's panels are always dark.
                accent: look::accent(s.accent, true),
            };
            let underway = Underway::begin();
            overlay::open(opts, token, |ended| {
                on_main(move || {
                    overlay_ended(ended);
                    drop(underway);
                })
            });
        }
        Command::Last => match s.last_region.and_then(still_on_screen) {
            Some(rect) => capture_now(Area::Rect(rect), &s),
            // Nothing captured yet, or it was on a monitor that's gone: choose one.
            None => run(Command::Region, token),
        },
        Command::Settings => settings_ui::open(settings_ui::Page::General, token),
        Command::Welcome => settings_ui::open(settings_ui::Page::Welcome, token),
        Command::Quit => {
            with(|a| a.main_loop.quit());
        }
    }
}

/// A remembered region, cut down to what's still on a screen. `None` if that's next to nothing.
fn still_on_screen([x, y, w, h]: [i32; 4]) -> Option<IRect> {
    Some(IRect::new(x, y, w, h).intersect(&capture::virtual_screen())).filter(|r| r.w >= 2 && r.h >= 2)
}

/// Runs `cmd` in a moment, once a menu that's closing is off the screen.
pub fn run_soon(cmd: Command) {
    glib::timeout_add_local_once(Duration::from_millis(180), move || guarded(|| run(cmd, None)));
}

/// How the overlay ended.
pub enum Ended {
    Finished(Finished),
    /// It never opened: the screen couldn't be captured, or no window could be made.
    CouldNotCapture(capture::Failure),
    /// It panicked. The crash file has what happened.
    Crashed,
}

fn overlay_ended(ended: Ended) {
    match ended {
        Ended::Finished(done) => finish(done),
        Ended::CouldNotCapture(why) => could_not_capture(&why),
        Ended::Crashed => crash::report("The capture"),
    }
}

fn could_not_capture(why: &capture::Failure) {
    let refused = matches!(why, capture::Failure::Portal(portal::Failure::Declined | portal::Failure::Failed(_)));
    let allow = || settings_ui::open(settings_ui::Page::Allow, hotkey::take_token());
    match capture::allowed_by_gnome() {
        capture::Allowed::NotAsked if refused => return allow(),
        // They said no once, so a window doesn't come up over it again unless they ask for it.
        capture::Allowed::No if refused => {
            notify::show("Couldn't capture the screen", capture::TURNED_DOWN, None, notify::Click::Run("Ask again", Box::new(allow)), true);
            return;
        }
        _ => {}
    }
    notify::show("Couldn't capture the screen", &why.advice(), None, notify::Click::None, true);
}

/// What to capture with no overlay.
enum Area {
    /// A rectangle of the desktop.
    Rect(IRect),
    /// The monitor the pointer is on.
    Screen,
}

/// Capture with no overlay, and copy or save it as Enter would. On a worker: through a portal
/// the picture takes most of a second to come.
fn capture_now(area: Area, s: &Settings) {
    if overlay::is_open() {
        return;
    }
    notify::close();
    let (with_pointer, enter, tool, style) = (s.capture_cursor, s.enter_action, s.tool, s.style);
    spawn(move || {
        let rect = match area {
            Area::Rect(rect) => Some(rect),
            Area::Screen => {
                let monitors = capture::monitors();
                capture::monitor_under_pointer(&monitors).map(|m| m.rect)
            }
        };
        let shot = rect.ok_or(capture::Failure::NoDisplay).and_then(|rect| Ok((rect, capture::grab(rect, with_pointer)?)));
        Job::Captured { shot, enter, tool, style }
    });
}

/// Results from worker threads.
enum Job {
    /// A capture made with no overlay, or why there isn't one.
    Captured { shot: Result<(IRect, Image), capture::Failure>, enter: EnterAction, tool: prism_core::doc::Tool, style: prism_core::doc::Style },
    /// Ready for the clipboard. The capture comes too: a clipboard that won't take it mustn't
    /// be the end of it.
    CopyReady { img: Image, png: Option<Vec<u8>>, thumb: Image, saved: Option<Result<Kept, String>> },
    /// Saved, or not: then the capture comes back with the reason, so it can still be saved
    /// somewhere else rather than being lost.
    Saved { result: Result<Kept, (String, Image)>, thumb: Image },
    Ocr { result: Result<String, String> },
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

/// The folders to fall back on when a capture can't be saved in `tried`: the Screenshots folder
/// under the user's pictures, then one of Prism's own.
fn spare_dirs(tried: &Path) -> Vec<PathBuf> {
    [util::default_save_dir(), util::spare_dir()].into_iter().filter(|dir| dir != tried).collect()
}

/// Save a capture's PNG where it's meant to go. If that can't be done, it goes into the first
/// of `spares` that will take it, so that it's on the disk rather than held only by a
/// notification. The answer then says why it isn't where it was meant to be.
fn save_or_keep(png: &[u8], size: (u32, u32), to: &SaveTo, spares: impl FnOnce() -> Vec<PathBuf>) -> Result<Kept, String> {
    let (first, base) = match to {
        Ok(path) => {
            // Replacing a file that's there only once the new one is whole.
            let written = util::write_atomic(path, png).map(|_| path.clone()).map_err(|e| format!("Can't write {}: {e}", path.display()));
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
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    write_new(dir, base, "png", png)
}

/// Write `bytes` to the first of `base.ext`, `base (2).ext`… that isn't there yet. A name is
/// claimed by creating its file, which the kernel lets only one taker do, so two captures
/// finishing in the same second can't both settle on a name and one overwrite the other. When
/// every name is taken that's reported: nothing already in the folder is ever written over.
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
                        Err(format!("Can't write {}: {e}", path.display()))
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("Can't write {}: {e}", path.display())),
        }
    }
    Err(format!("{} already has {} files named \u{201C}{base}\u{201D}. Choose another folder or file name in Settings.", dir.display(), naming::MAX_CANDIDATES))
}

fn spawn(f: impl FnOnce() -> Job + Send + 'static) {
    let underway = Underway::begin();
    let started = std::thread::Builder::new().name("prism-job".into()).spawn(move || {
        // A panic is in the crash file by now. Say so here, rather than never answering.
        let job = crash::guard(f).unwrap_or(Job::Crashed);
        on_main(move || {
            job_done(job);
            drop(underway);
        });
    });
    if started.is_err() {
        notify::show("Couldn't finish the capture", "The system wouldn't start the work. Try again.", None, notify::Click::None, true);
    }
}

/// A capture made small for its notification.
fn thumbnail(img: &Image) -> Image {
    notify::thumbnail(img, 256, 256)
}

/// Save `img` on a worker: to the file the user chose, or into the folder under a fresh name.
/// If that can't be done it's saved in a spare folder instead. Only if nowhere takes it does
/// the capture come back, with the reason.
fn save_job(img: Image, to: SaveTo) {
    spawn(move || {
        let thumb = thumbnail(&img);
        let tried = match &to {
            Ok(path) => path.parent().map(Path::to_path_buf).unwrap_or_default(),
            Err((dir, _)) => dir.clone(),
        };
        let result = prism_core::image::encode_png(&img).and_then(|png| save_or_keep(&png, (img.w, img.h), &to, || spare_dirs(&tried)));
        Job::Saved { result: result.map_err(|e| (e, img)), thumb }
    });
}

/// Where the file chooser starts, and the name it suggests, for a capture of this size.
pub fn save_as_suggestion(w: u32, h: u32) -> (PathBuf, String) {
    let pattern = with(|a| a.settings.file_name.clone()).unwrap_or_else(|| Settings::default().file_name);
    (current_save_dir(), format!("{}.png", naming::format_name(&pattern, util::now_stamp(), w, h)))
}

/// The overlay's Save As: ask where to save a capture of this size, with the overlay's window
/// as the dialog's parent where it can be one. Called from the overlay's thread; `answer` is
/// called on the main one, with nothing if the dialog was closed or there's none to show.
pub fn ask_where_to_save(parent: String, (w, h): (u32, u32), answer: impl FnOnce(Option<PathBuf>) + Send + 'static) {
    on_main(move || {
        let (dir, name) = save_as_suggestion(w, h);
        // Shared, so it's answered even if the chooser can't be asked.
        let answer = Rc::new(Cell::new(Some(answer)));
        let chosen = answer.clone();
        let asked = portal::save_file(&parent, "Save As", &dir, &name, move |path| {
            CHOOSER.take();
            if let Some(answer) = chosen.take() {
                answer(path);
            }
        });
        match asked {
            Some(pending) => {
                let back = move || {
                    pending.cancel();
                    if let Some(answer) = answer.take() {
                        answer(None);
                    }
                };
                CHOOSER.set(Some(Box::new(back)));
            }
            None => {
                util::log("Save As needs the desktop's file chooser (xdg-desktop-portal), and there's none");
                if let Some(answer) = answer.take() {
                    answer(None);
                }
            }
        }
    });
}

/// A capture that couldn't be saved where it was meant to go: ask where to put it instead. The
/// notification that says it couldn't be saved does this when clicked. Closing the file chooser
/// keeps the offer up.
fn save_elsewhere(img: Rc<Image>) {
    let (dir, name) = save_as_suggestion(img.w, img.h);
    let kept = img.clone();
    let asked = portal::save_file("", "Save capture", &dir, &name, move |answer| {
        guarded(|| match answer {
            Some(path) => save_job(Rc::try_unwrap(img).unwrap_or_else(|shared| (*shared).clone()), Ok(path)),
            None => offer_to_save_elsewhere("Not saved yet \u{00B7} click to choose where", "The capture is kept while this is showing.", img),
        })
    });
    if asked.is_none() {
        offer_to_save_elsewhere("Not saved yet", "This desktop has no file chooser to ask with. Set another folder in Settings, then capture again.", kept);
    }
}

fn offer_to_save_elsewhere(title: &str, body: &str, img: Rc<Image>) {
    let thumb = thumbnail(&img);
    if QUITTING.get() {
        // Nobody will be here to choose: keep it where it can be found.
        let pattern = with(|a| a.settings.file_name.clone()).unwrap_or_else(|| Settings::default().file_name);
        let kept = prism_core::image::encode_png(&img).and_then(|png| save_or_keep(&png, (img.w, img.h), &Err((util::spare_dir(), pattern)), Vec::new));
        if let Ok(Kept { path, .. }) = kept {
            notify::show("Saved as Prism quit", &format!("{body} It's in {}.", path.display()), Some(&thumb), notify::Click::None, true);
            KEPT_ON_QUITTING.set(true);
        }
        return;
    }
    notify::show(title, body, Some(&thumb), notify::Click::Run("Choose where", Box::new(move || save_elsewhere(img))), true);
}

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
    match done.outcome {
        Outcome::Cancel => {}
        Outcome::Copy(img) => copy_job(img, save_copies, dir, pattern),
        Outcome::CopyAndSave(img) => copy_job(img, true, dir, pattern),
        Outcome::Save(img) => save_job(img, Err((dir, pattern))),
        Outcome::SaveTo(img, path) => save_job(img, Ok(path)),
        Outcome::Ocr(img) => spawn(move || Job::Ocr { result: ocr::recognize(&img) }),
        Outcome::Color(c) => {
            let hex = format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b);
            if clipboard::set_text(&hex) {
                notify(&format!("Copied {hex}"), &format!("rgb({}, {}, {})", c.r, c.g, c.b), None, notify::Click::None);
            } else {
                could_not_copy();
            }
        }
    }
}

/// Encode once on a worker; the PNG goes on the clipboard and, if asked, to a file.
fn copy_job(img: Image, save: bool, dir: PathBuf, pattern: String) {
    spawn(move || {
        let png = prism_core::image::encode_png(&img);
        let saved = save.then(|| match &png {
            Ok(png) => save_or_keep(png, (img.w, img.h), &Err((dir.clone(), pattern)), || spare_dirs(&dir)),
            Err(e) => Err(e.clone()),
        });
        let thumb = thumbnail(&img);
        Job::CopyReady { img, png: png.ok(), thumb, saved }
    });
}

/// A confirmation that things went as asked, which Settings can turn off.
fn notify(title: &str, body: &str, thumb: Option<&Image>, click: notify::Click) {
    if with(|a| a.settings.notify).unwrap_or(true) {
        notify::show(title, body, thumb, click, false);
    }
}

/// For text. A capture that can't be copied is offered to be saved instead.
fn could_not_copy() {
    notify::show("Couldn't copy", "The clipboard isn't answering. Try again.", None, notify::Click::None, true);
}

/// Say that a capture was saved, but not where it was meant to go, and why. Shown whatever
/// Settings says about notifications, and kept in the desktop's list: the capture isn't where
/// it will be looked for.
fn saved_elsewhere(title: &str, why: &str, path: PathBuf, thumb: &Image) {
    let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
    notify::show(title, &format!("{why} It's in {folder} instead."), Some(thumb), notify::Click::Reveal(path), true);
}

fn job_done(job: Job) {
    match job {
        Job::Captured { shot: Ok((rect, img)), enter, tool, style } => {
            let outcome = match enter {
                EnterAction::Copy => Outcome::Copy(img),
                EnterAction::Save => Outcome::Save(img),
                EnterAction::CopyAndSave => Outcome::CopyAndSave(img),
            };
            finish(Finished { outcome, tool, style, screen_rect: Some(rect) });
        }
        Job::Captured { shot: Err(why), .. } => could_not_capture(&why),
        Job::CopyReady { img, png, thumb, saved } => {
            let ok = clipboard::set_image(&img, png.as_deref());
            match (ok, saved) {
                (false, None) => offer_to_save_elsewhere("Couldn't copy \u{00B7} click to save it instead", "The clipboard isn't answering.", Rc::new(img)),
                (false, Some(Err(e))) => offer_to_save_elsewhere("Couldn't copy or save \u{00B7} click to choose where", &e, Rc::new(img)),
                (false, Some(Ok(Kept { path, instead_of }))) => {
                    let body = instead_of.unwrap_or_else(|| "The clipboard isn't answering.".into());
                    notify::show("Saved, but not copied \u{00B7} click to show", &format!("{body} It's in {}.", path.display()), Some(&thumb), notify::Click::Reveal(path), true);
                }
                (true, Some(Ok(Kept { path, instead_of: None }))) => notify("Copied and saved · click to show", &file_label(&path), Some(&thumb), notify::Click::Reveal(path)),
                (true, Some(Ok(Kept { path, instead_of: Some(why) }))) => saved_elsewhere("Copied, and saved somewhere else · click to show", &why, path, &thumb),
                (true, Some(Err(e))) => {
                    notify::show("Copied, but not saved", &e, Some(&thumb), notify::Click::None, true);
                }
                (true, None) => notify("Copied to clipboard", "Paste it anywhere with Ctrl+V", Some(&thumb), notify::Click::None),
            }
        }
        Job::Saved { result: Ok(Kept { path, instead_of: None }), thumb } => {
            notify("Saved · click to show", &file_label(&path), Some(&thumb), notify::Click::Reveal(path));
        }
        Job::Saved { result: Ok(Kept { path, instead_of: Some(why) }), thumb } => {
            saved_elsewhere("Saved somewhere else · click to show", &why, path, &thumb);
        }
        Job::Saved { result: Err((e, img)), thumb } => {
            // Nowhere would take it, the spare folders included. It's held by the notification
            // for as long as that's up, and a click saves it somewhere of the user's choosing.
            drop(thumb);
            offer_to_save_elsewhere("Couldn't save \u{00B7} click to choose where", &e, Rc::new(img));
        }
        Job::Crashed => crash::report("The capture"),
        Job::Ocr { result: Ok(text) } if text.trim().is_empty() => {
            notify::show("No text found", "Try a larger selection, or text with more contrast.", None, notify::Click::None, true);
        }
        Job::Ocr { result: Ok(text) } => {
            if clipboard::set_text(&text) {
                let lines = text.lines().count();
                let title = if lines == 1 { "Copied text".to_string() } else { format!("Copied {lines} lines of text") };
                notify(&title, &text, None, notify::Click::None);
            } else {
                could_not_copy();
            }
        }
        Job::Ocr { result: Err(e) } => {
            notify::show("Couldn't read text", &e, None, notify::Click::None, true);
        }
    }
}

fn file_label(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn on_tray(choice: tray::Choice) {
    use tray::Choice as C;
    match choice {
        // Let the menu fade out before the screen is captured.
        C::Region | C::Activate => run_soon(Command::Region),
        C::Screen => run_soon(Command::Screen),
        C::Text => run_soon(Command::Text),
        C::OpenFolder => {
            if let Some(dir) = with(|a| a.save_dir()) {
                let _ = std::fs::create_dir_all(&dir);
                util::open_path(&dir);
            }
        }
        C::Settings => run(Command::Settings, None),
        C::Quit => run(Command::Quit, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::util::tests::Folder;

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
        assert!(spares.iter().any(|dir| dir.ends_with("Unsaved captures")));
        assert_eq!(spare_dirs(Path::new("/somewhere/else")).len(), 2);
    }

    #[test]
    fn a_command_reads_back_as_it_is_written() {
        for command in [Command::Region, Command::Screen, Command::Text, Command::Last, Command::LastMarkup, Command::Settings, Command::Welcome, Command::Quit] {
            assert_eq!(Command::parse(command.as_str()), Some(command));
            assert_eq!(Command::parse(&format!("--{}", command.as_str())), Some(command));
        }
        assert_eq!(Command::parse("--nonsense"), None);
    }

    #[test]
    fn the_first_shortcuts_stay_clear_of_the_desktops_own() {
        let first = first_settings();
        for key in keys(&first) {
            assert!(!key.to_ascii_lowercase().contains("print"), "{key} would fight the desktop's screenshot key");
            assert!(hotkey::parse(&key).is_ok_and(|chord| chord.is_some()), "{key}");
        }
    }
}
