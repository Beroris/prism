//! The resident part: a hidden window that owns the tray icon and hotkeys, opens the overlay,
//! and finishes captures (clipboard, files, OCR) once the overlay is gone.
//!
//! Idle cost is one thread blocked in `GetMessageW`. Encoding, saving and OCR run on short-lived
//! worker threads that post their result back here.

use crate::overlay::{self, Finished, Mode, Outcome};
use crate::util::{APP_NAME, Mailbox, SendHwnd, wide};
use crate::{capture, clipboard, hotkey, keyhook, settings_win, system, toast, tray};
use prism_core::settings::{EnterAction, Loaded, Settings, WindowsKey};
use prism_core::{IRect, Image, naming};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, KillTimer, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetTimer, WM_APP,
    WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};
use windows::core::PCWSTR;

pub const WM_OVERLAY_DONE: u32 = WM_APP + 1;
pub const WM_JOB_DONE: u32 = WM_APP + 2;
pub const WM_TRAY: u32 = WM_APP + 3;
/// Win+Shift+S was pressed (from the keyboard hook).
pub const WM_SNIP_KEY: u32 = WM_APP + 4;
pub const MAIN_CLASS: &str = "PrismMain";
/// Marks our WM_COPYDATA messages.
pub const COPYDATA_TAG: usize = 0x5348_4F54;

const HK_REGION: i32 = 1;
const HK_SCREEN: i32 = 2;
const HK_TEXT: i32 = 3;
const HK_LAST: i32 = 5;
const HK_LAST_MARKUP: i32 = 6;
/// Print Screen on its own, which captures a region once it's taken from Snipping Tool.
const HK_PRINT_SCREEN: i32 = 4;
/// The hotkey ids in the order the settings window lists them: region, screen, text, the last
/// region straight away and to mark up, and then Print Screen, which has a switch of its own.
const HOTKEY_SLOTS: [i32; 6] = [HK_REGION, HK_SCREEN, HK_TEXT, HK_LAST, HK_LAST_MARKUP, HK_PRINT_SCREEN];
/// Where Print Screen comes in `HOTKEY_SLOTS`, for the settings window.
pub const PRINT_SCREEN_SLOT: usize = 5;
/// Windows' own Win+Shift+S and Win+S, held while Explorer leaves them alone: see `take_win_keys`.
const HK_SNIP: i32 = 7;
const HK_SEARCH: i32 = 8;
const WIN_SLOTS: [i32; 2] = [HK_SNIP, HK_SEARCH];
const TRAY_CLICK_TIMER: usize = 10;
/// Registers Print Screen again a few times after it's taken: see `App::hold_print_screen`.
const PRINT_SCREEN_TIMER: usize = 13;
/// Tries a settings file that couldn't be read again, until it can be.
const UNREAD_TIMER: usize = 14;
const UNREAD_EVERY_MS: u32 = 3000;
const PRINT_SCREEN_EVERY_MS: u32 = 400;
const PRINT_SCREEN_TIMES: u32 = 5;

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
    /// Install the downloaded update, or look for one.
    Update,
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
            "update" => Some(Command::Update),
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
            Command::Update => "update",
            Command::Quit => "quit",
        }
    }
}

struct App {
    hwnd: HWND,
    settings: Settings,
    path: PathBuf,
    mtime: Option<SystemTime>,
    /// False when the file on disk didn't parse or couldn't be read: we never overwrite what the
    /// user wrote.
    writable: bool,
    /// The file is there but couldn't be read, so it's tried again until it can be.
    unread: bool,
    taskbar_created: u32,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// The settings window is listening for a new shortcut, so Prism's own are let go until it's
    /// done. Otherwise pressing Print Screen there would start a capture.
    static PAUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Win+Shift+S was given back since Prism started, and the Win+S keys are Explorer's to have
    /// again (see `passes_keys_on`). Explorer only notices that it may have Win+Shift+S and Win+S
    /// when it next starts, so until then Prism holds them and passes them on to Snipping Tool
    /// and Search.
    static HANDED_BACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many more times to register Print Screen again.
    static PRINT_SCREEN_LEFT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The popup about the settings file not being writable has been shown since it last saved.
    static SAVE_FAILURE_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Finished captures from the overlay, and results from worker threads, on their way here.
static FINISHED: Mailbox<Finished> = Mailbox::new();
static JOBS: Mailbox<Job> = Mailbox::new();

/// The overlay hands over how it ended. The work happens here, once it's off the screen.
pub fn overlay_done(main: SendHwnd, done: Finished) {
    FINISHED.post(main, WM_OVERLAY_DONE, done);
}

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.borrow_mut().as_mut().map(f))
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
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
            match Settings::read(&self.path, 1, Settings::load) {
                Loaded::Invalid(..) => return Saved::FileHasError,
                Loaded::Unreadable(..) => return Saved::CouldNotRead,
                Loaded::Ok(_) | Loaded::Missing(_) => {}
            }
        }
        match crate::util::write_atomic(&self.path, self.settings.to_json().as_bytes()) {
            Ok(()) => {
                self.mtime = mtime(&self.path);
                Saved::Yes
            }
            Err(e) => {
                crate::util::log(&format!("settings: couldn't write {}: {e}", self.path.display()));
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
                "Couldn't save your settings",
                &format!("{APP_NAME} can't write to {}. Changes last until it quits.", self.path.display()),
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
        match Settings::read(&self.path, if was_unread { 1 } else { 4 }, Settings::load) {
            Loaded::Ok(s) => {
                self.settings = s;
                toast::set_position(self.settings.popup_position);
                self.writable = true;
                let _ = self.register_hotkeys();
                tray::set_tip(self.hwnd, WM_TRAY, &tray_tip(&self.settings));
                settings_win::settings_changed();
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
        unsafe {
            SetTimer(Some(self.hwnd), UNREAD_TIMER, UNREAD_EVERY_MS, None);
        }
        toast::show("Couldn't read your settings file", &format!("{meanwhile} {why}"), None, None, toast::Click::Reveal(self.path.clone()));
    }

    /// Register all hotkeys; returns the ones that failed, as (id, message). Does nothing while
    /// the settings window is recording a shortcut: they're registered when it's done.
    fn register_hotkeys(&self) -> Vec<(i32, String)> {
        if PAUSED.with(|p| p.get()) {
            return Vec::new();
        }
        let h = &self.settings.hotkeys;
        let print_screen = if has_key(&self.settings, WindowsKey::PrintScreen) && uses_print_screen(&self.settings) { "PrintScreen" } else { "" }.to_string();
        let failed = [(HK_REGION, &h.region), (HK_SCREEN, &h.screen), (HK_TEXT, &h.text), (HK_LAST, &h.last), (HK_LAST_MARKUP, &h.last_markup), (HK_PRINT_SCREEN, &print_screen)]
            .into_iter()
            .filter_map(|(id, text)| hotkey::register(self.hwnd, id, text).err().map(|e| (id, e)))
            .collect();
        self.take_win_keys();
        failed
    }

    /// Take Win+Shift+S, and Win+S for Search, while that key is switched on. Explorer is told
    /// to leave them alone, and once it has (from its next start) they're ordinary hotkeys, which
    /// also work over admin windows. Until then the keyboard hook catches Win+Shift+S, everywhere
    /// but over admin windows. Returns false if Win+Shift+S couldn't be taken either way.
    fn take_win_keys(&self) -> bool {
        if PAUSED.with(|p| p.get()) {
            return true;
        }
        let on = has_key(&self.settings, WindowsKey::WinShiftS);
        let handed_back = !on && HANDED_BACK.with(|h| h.get());
        let snip = (on || handed_back) && hotkey::register(self.hwnd, HK_SNIP, "Win+Shift+S").is_ok();
        if !snip {
            hotkey::unregister(self.hwnd, HK_SNIP);
        }
        // While Explorer still has Win+S, this fails and Explorer goes on opening Search itself.
        if (on && self.settings.win_s_search) || handed_back {
            let _ = hotkey::register(self.hwnd, HK_SEARCH, "Win+S");
        } else {
            hotkey::unregister(self.hwnd, HK_SEARCH);
        }
        let hooked = keyhook::set_enabled(on && !snip, SendHwnd::new(self.hwnd), WM_SNIP_KEY);
        !on || snip || hooked
    }

    /// Take Print Screen again. Windows lets go of the key a moment after its setting changes, and
    /// a hotkey registered before that is dropped along with it, without a word: registering
    /// succeeded, and the key does nothing. So it's registered again until that's over.
    fn hold_print_screen(&self) {
        if has_key(&self.settings, WindowsKey::PrintScreen) && uses_print_screen(&self.settings) && !PAUSED.with(|p| p.get()) {
            let _ = hotkey::register(self.hwnd, HK_PRINT_SCREEN, WindowsKey::PrintScreen.keys());
        }
    }

    fn save_dir(&self) -> PathBuf {
        if self.settings.save_dir.trim().is_empty() { crate::util::default_save_dir() } else { PathBuf::from(self.settings.save_dir.trim()) }
    }

    /// Before one of Snipping Tool's keys is taken: note how Windows has it set, and get that
    /// note into the settings file. If Windows won't say, or the file can't be written, nothing
    /// is noted and nothing must be taken: Prism can stop at any moment after changing Windows'
    /// settings, and the file is the only thing that would still know what to put back.
    fn note_key_before(&mut self, key: WindowsKey) -> Result<(), NotNoted> {
        let noted = self.settings.keys_before;
        if noted.is_some_and(|note| note.holds(key)) {
            // Noted when the key was first taken. It's taken again on every start, and how
            // Windows is set by then is Prism's doing: it mustn't take the note's place.
            return Ok(());
        }
        // If Windows won't say how it's set, there's nothing true to note.
        let Some(now) = system::note_key(key, noted.unwrap_or_default()) else { return Err(NotNoted::Unread) };
        self.settings.keys_before = Some(now);
        if self.save_settings() == Saved::Yes {
            return Ok(());
        }
        self.settings.keys_before = noted;
        Err(NotNoted::Unsaved)
    }
}

/// Whether Prism may answer to one of Snipping Tool's keys: it's switched on, and how Windows had
/// it is noted. Without the note Windows was left alone, and so is the key.
fn has_key(settings: &Settings, key: WindowsKey) -> bool {
    settings.takes(key) && settings.keys_before.is_some_and(|note| note.holds(key))
}

/// Whether giving one of Snipping Tool's keys back is still owed: its switch is off, and the
/// note of how Windows was set still holds it. Windows refused when it was tried, or Prism
/// stopped before it got that far.
fn hand_back_owed(settings: &Settings, key: WindowsKey) -> bool {
    !settings.takes(key) && settings.keys_before.is_some_and(|note| note.holds(key))
}

/// [`hand_back_owed`] as things stand, for the settings window to say so.
pub fn key_hand_back_owed(key: WindowsKey) -> bool {
    with(|a| hand_back_owed(&a.settings, key)).unwrap_or(false)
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
    /// Shortcuts that couldn't be registered, by their place in the settings window (region,
    /// second region shortcut, screen, text).
    pub hotkey_problems: Vec<(usize, String)>,
    /// How it went for each of Snipping Tool's keys whose switch moved.
    pub windows_keys: Vec<(WindowsKey, Takeover)>,
}

/// What stopped a note being made of how Windows had one of Snipping Tool's keys set. The two are
/// put right in different places, so each is said in its own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotNoted {
    /// Windows wouldn't say how it's set.
    Unread,
    /// The settings file couldn't be written.
    Unsaved,
}

/// How taking one of Snipping Tool's keys, or giving it back, went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takeover {
    Done,
    /// Windows' own setting couldn't be changed, or Win+Shift+S couldn't be claimed.
    Failed,
    /// Nothing in Windows was changed: the note of how it was set couldn't be made first.
    NotNoted(NotNoted),
}

/// Make one change from the settings window, save it, and put it into effect. Only what
/// changed is re-applied: shortcuts are registered again only if they changed, and each of
/// Snipping Tool's keys is only touched when its own switch moves.
pub fn update_settings(change: impl FnOnce(&mut Settings)) -> Applied {
    let Some((saved, keys_changed, search_changed, moved)) = with(|a| {
        // First what the file says now: the change is made to that, not to what it used to say.
        a.reload_if_changed();
        let before = a.settings.clone();
        change(&mut a.settings);
        let moved: Vec<WindowsKey> = WindowsKey::ALL.into_iter().filter(|key| before.takes(*key) != a.settings.takes(*key)).collect();
        if !moved.is_empty() {
            // Choosing here counts as being asked, so the first-run question never comes back.
            a.settings.printscreen_prompted = true;
        }
        let saved = a.save_settings();
        let keys_changed = before.hotkeys != a.settings.hotkeys;
        if keys_changed || !moved.is_empty() {
            tray::set_tip(a.hwnd, WM_TRAY, &tray_tip(&a.settings));
        }
        (saved, keys_changed, before.win_s_search != a.settings.win_s_search, moved)
    }) else {
        return Applied { saved: Saved::CouldNotWrite, ..Applied::default() };
    };
    let windows_keys: Vec<(WindowsKey, Takeover)> = moved.into_iter().map(|key| (key, apply_windows_key(key))).collect();
    if search_changed {
        with(|a| a.take_win_keys());
    }
    let failed = if keys_changed || !windows_keys.is_empty() { with(|a| a.register_hotkeys()).unwrap_or_default() } else { Vec::new() };
    let hotkey_problems = failed.into_iter().filter_map(|(id, message)| HOTKEY_SLOTS.iter().position(|slot| *slot == id).map(|at| (at, message))).collect();
    Applied { saved, hotkey_problems, windows_keys }
}

/// Let go of Prism's shortcuts while the settings window records a new one (`true`), and take
/// them back afterwards (`false`).
pub fn pause_shortcuts(paused: bool) {
    PAUSED.with(|p| p.set(paused));
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    if paused {
        release_all(hwnd);
    } else {
        // Takes Win+Shift+S and Win+S back too, or the hook if Explorer still has them.
        let _ = with(|a| a.register_hotkeys());
    }
}

/// Let go of every shortcut and the keyboard hook.
fn release_all(hwnd: HWND) {
    for id in HOTKEY_SLOTS.into_iter().chain(WIN_SLOTS) {
        hotkey::unregister(hwnd, id);
    }
    keyhook::set_enabled(false, SendHwnd::new(hwnd), WM_SNIP_KEY);
}

/// Whether Win+Shift+S is still caught by the keyboard hook rather than registered, because
/// Explorer hasn't restarted since that key was turned on. Over admin windows it
/// still opens Snipping Tool until then.
pub fn snip_key_waiting() -> bool {
    keyhook::enabled()
}

/// Where captures are saved now.
pub fn current_save_dir() -> PathBuf {
    with(|a| a.save_dir()).unwrap_or_else(crate::util::default_save_dir)
}

pub fn create_window() -> Option<HWND> {
    unsafe {
        let class = wide(MAIN_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).ok()?.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let title = wide(APP_NAME);
        // A real (never shown) top-level window rather than a message-only one: message-only
        // windows don't get the TaskbarCreated broadcast needed to restore the tray icon.
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(GetModuleHandleW(None).ok()?.into()),
            None,
        )
        .ok()
    }
}

/// Set up state, tray and hotkeys. `first_command` runs once everything is ready.
pub fn start(hwnd: HWND, first_command: Option<Command>, background: bool, updated: bool) {
    let path = crate::util::data_dir().join("settings.json");
    let mut unread = None;
    let (settings, first_run, writable, load_error) = match Settings::read(&path, 10, Settings::load) {
        Loaded::Ok(s) => (s, false, true, None),
        Loaded::Missing(s) => (s, true, true, None),
        Loaded::Invalid(s, e) => (s, false, false, Some(e)),
        Loaded::Unreadable(s, e) => {
            unread = Some(e);
            (s, false, false, None)
        }
    };
    let taskbar_created = unsafe { RegisterWindowMessageW(PCWSTR(wide("TaskbarCreated").as_ptr())) };
    let mut app = App { hwnd, settings, path: path.clone(), mtime: mtime(&path), writable, unread: unread.is_some(), taskbar_created };
    toast::set_position(app.settings.popup_position);
    if first_run {
        app.save_quietly();
    }
    tray::add(hwnd, WM_TRAY, &tray_tip(&app.settings));
    let failures = app.register_hotkeys();
    let prompted = app.settings.printscreen_prompted;
    // Someone new gets the welcome, which asks which keys open Prism. A command from a launcher
    // runs instead, and the welcome, with its question, waits for the next ordinary start.
    // Neither is for someone whose settings are there but couldn't be made out: they've answered.
    let new_here = writable && !app.settings.onboarded;
    let welcome = new_here && first_command.is_none();
    // Taken again on every start, as Windows updates sometimes reset the Print Screen setting.
    // And a key that was turned off without Windows being put back as it was: tried again on
    // every start until it is, so a refusal or a stop part-way doesn't leave it so for good.
    let to_apply: Vec<WindowsKey> = WindowsKey::ALL.into_iter().filter(|key| app.settings.takes(*key) || hand_back_owed(&app.settings, *key)).collect();
    let takes_any = WindowsKey::ALL.into_iter().any(|key| app.settings.takes(key));
    APP.with(|a| *a.borrow_mut() = Some(app));

    // The news of this start, and the only one: another popup would take its place.
    let troubled = unread.is_some() || load_error.is_some();
    if let Some(e) = unread {
        with(|a| a.say_unread("Using defaults until it can be read.", &e));
    }
    if let Some(e) = load_error {
        toast::show("Settings file has an error", &format!("Using defaults until it's fixed. {e}"), None, None, toast::Click::Open(path));
    }

    let region_failed = failures.iter().any(|(id, _)| *id == HK_REGION);
    let mut reported = false;
    for key in to_apply {
        apply_windows_key(key);
    }
    if welcome {
        if !prompted {
            with(|a| {
                a.settings.printscreen_prompted = true;
                a.save_quietly();
            });
        }
    } else if writable && !new_here && !takes_any && !prompted && system::snipping_owns_printscreen() {
        with(|a| {
            a.settings.printscreen_prompted = true;
            a.save_quietly();
        });
        let yes = system::ask(
            hwnd,
            "Windows Snipping Tool is using Win+Shift+S and Print Screen.\n\nLet Prism use both shortcuts instead? You can choose just one, or give them back, any time in Settings, under Shortcuts.",
        );
        if yes {
            take_both_keys();
        }
        reported = region_failed;
    }
    let failures: Vec<String> =
        failures.into_iter().filter(|(id, _)| !(reported && *id == HK_REGION)).map(|(_, m)| m).collect();
    // What went wrong last time comes first: it's said once, and nowhere else. Shortcuts that
    // are taken are said again at every start for as long as they are.
    if troubled {
        // Said so above. A crash is kept for the next start to tell.
    } else if crate::crash::report_last_run() {
        // Said so: the other news can wait for a start that didn't follow a crash.
    } else if !failures.is_empty() {
        toast::show("Some shortcuts aren't available", &failures.join("; "), None, None, toast::Click::None);
    } else if updated {
        toast::show(
            &format!("Updated to {APP_NAME} {}", env!("CARGO_PKG_VERSION")),
            "Click to see what's new.",
            None,
            None,
            toast::Click::Open(crate::update::this_version_page()),
        );
    } else if first_run && first_command.is_none() && !background && !welcome {
        let key = with(|a| region_keys(&a.settings)).unwrap_or_default();
        toast::show(&format!("{APP_NAME} is running"), &format!("Press {key} to capture. It lives in the tray."), None, None, toast::Click::None);
    }
    crate::update::start(hwnd);
    if welcome {
        settings_win::open_welcome();
    }
    if let Some(c) = first_command {
        run(c);
    }
}

/// The settings file couldn't be read at the start, or later, and now it has been. What a start
/// does with the settings is done now.
fn settings_read_at_last() {
    let Some((true, keys)) = with(|a| {
        let keys: Vec<WindowsKey> = WindowsKey::ALL.into_iter().filter(|key| a.settings.takes(*key) || hand_back_owed(&a.settings, *key)).collect();
        (a.writable, keys)
    }) else {
        return;
    };
    for key in keys {
        apply_windows_key(key);
    }
    let failures: Vec<String> = with(|a| a.register_hotkeys()).unwrap_or_default().into_iter().map(|(_, message)| message).collect();
    if !failures.is_empty() {
        toast::show("Some shortcuts aren't available", &failures.join("; "), None, None, toast::Click::None);
    }
}

/// Whether Print Screen on its own needs registering for region capture: its switch is on, and
/// the region shortcut isn't already Print Screen.
fn uses_print_screen(s: &Settings) -> bool {
    s.take_print_screen && !prism_core::settings::is_print_screen(&s.hotkeys.region)
}

/// Every shortcut that starts a region capture, the main one first: Win+Shift+S once it's
/// Prism's, as it's the one most people reach for, then Print Screen, then Prism's own.
pub fn region_key_list(s: &Settings) -> Vec<String> {
    let snipping = if s.take_win_shift_s { "Win+Shift+S" } else { "" };
    let print_screen = if uses_print_screen(s) { "PrintScreen" } else { "" };
    [snipping, print_screen, s.hotkeys.region.trim()].into_iter().filter(|k| !k.is_empty()).map(String::from).collect()
}

/// "Win+Shift+S or PrintScreen or Ctrl+Alt+S".
fn region_keys(s: &Settings) -> String {
    region_key_list(s).join(" or ")
}

fn tray_tip(s: &Settings) -> String {
    format!("{APP_NAME} ({})", region_keys(s))
}

/// Take one of Snipping Tool's keys, or hand it back, as its switch says: the Windows Print
/// Screen setting, or Explorer's Win+S keys, which come with Win+Shift+S (see
/// `App::take_win_keys`). How Windows was set is noted in the settings file before anything is
/// taken, and handing the key back puts it as it was. The other key is left alone.
///
/// The order matters both ways. Taking: the note is on the disk before Windows is touched.
/// Handing back: Windows is put right before the note is dropped, and a note that couldn't be
/// acted on is kept for another try.
fn apply_windows_key(key: WindowsKey) -> Takeover {
    let changed: Result<bool, NotNoted> = with(|a| {
        if a.settings.takes(key) {
            a.note_key_before(key)?;
            let taken = system::take_key(key);
            if key == WindowsKey::PrintScreen {
                PRINT_SCREEN_LEFT.with(|left| left.set(PRINT_SCREEN_TIMES));
                unsafe {
                    SetTimer(Some(a.hwnd), PRINT_SCREEN_TIMER, PRINT_SCREEN_EVERY_MS, None);
                }
            }
            return Ok(taken);
        }
        if key == WindowsKey::PrintScreen {
            // Let go first, so it's free when Windows takes it up again.
            hotkey::unregister(a.hwnd, HK_PRINT_SCREEN);
        }
        let noted = a.settings.keys_before;
        let given_back = system::give_back_key(key, &mut a.settings.keys_before);
        if a.settings.keys_before != noted {
            a.save_quietly();
        }
        if key == WindowsKey::WinShiftS {
            // Going by the note as it was before it let the key go.
            HANDED_BACK.with(|h| h.set(passes_keys_on(noted)));
        }
        Ok(given_back)
    })
    .unwrap_or(Ok(false));
    // The shortcuts themselves are Prism's for as long as it runs, whatever Windows' settings
    // say, and they go when it quits.
    let claimed = with(|a| {
        let _ = a.register_hotkeys();
        a.take_win_keys()
    })
    .unwrap_or(false);
    match changed {
        Err(why) => Takeover::NotNoted(why),
        // Print Screen is an ordinary hotkey: if another app has it, `register_hotkeys` says so.
        Ok(true) if claimed || key == WindowsKey::PrintScreen => Takeover::Done,
        Ok(_) => Takeover::Failed,
    }
}

/// Whether, once Win+Shift+S is given back, Prism goes on holding Win+Shift+S and
/// Win+S and passes them on until Explorer next starts (see `HANDED_BACK`). Only where they're
/// Explorer's to have again. If the note says Explorer had been told to leave them alone before
/// Prism came, it still is: they go back to doing nothing, as they did then.
fn passes_keys_on(noted: Option<prism_core::settings::KeysBefore>) -> bool {
    noted.is_none_or(|was| !(was.win_s_held && was.win_s_off))
}

/// `prism.exe --restore-keys`, which the uninstaller runs: put Windows' Print Screen and Win+S
/// settings back as they were before Prism took them, whichever it has. The settings file keeps
/// the choice of keys, for a later reinstall, but no longer says the keys are
/// held. No window, no tray icon.
///
/// The exit code is 0 only when the keys are back, or Prism knows it never took them. It's 1 if
/// Windows wouldn't let a setting be put back, and 2 if the settings file is there but can't be
/// read or made sense of: it might have said the keys were taken, so the uninstaller is left to
/// fall back on what it can see for itself.
pub fn restore_keys() -> i32 {
    let path = crate::util::data_dir_path().join("settings.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        // No settings at all: Prism never ran here, so it never took anything.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
        Err(_) => return 2,
    };
    let Some(held) = keys_held(&text) else { return 2 };
    let Some(mut settings) = held else { return 0 };
    // Both are tried, even if Windows refuses one.
    let back = WindowsKey::ALL.map(|key| system::give_back_key(key, &mut settings.keys_before));
    // Uninstalling goes ahead either way: the keys that are back are back, which is what matters.
    let _ = crate::util::write_atomic(&path, settings.to_json().as_bytes());
    if back.contains(&false) { 1 } else { 0 }
}

/// From a settings file's text: the settings, if they say Prism holds any of Snipping Tool's keys, and
/// `Some(None)` if they say it doesn't. `None` if the text can't be made sense of, which is not
/// the same as holding nothing.
fn keys_held(text: &str) -> Option<Option<Settings>> {
    match Settings::load(Some(text)) {
        Loaded::Ok(settings) => Some(settings.keys_before.is_some().then_some(settings)),
        _ => None,
    }
}

/// A yes to the question asked of someone from before the welcome: both keys.
fn take_both_keys() {
    let saved = with(|a| {
        for key in WindowsKey::ALL {
            a.settings.set_takes(key, true);
        }
        a.settings.printscreen_prompted = true;
        a.save_quietly();
        tray::set_tip(a.hwnd, WM_TRAY, &tray_tip(&a.settings));
    });
    if saved.is_none() {
        return;
    }
    let went = WindowsKey::ALL.map(|key| (key, apply_windows_key(key)));
    let unnoted = went.iter().find_map(|(_, how)| match how {
        Takeover::NotNoted(why) => Some(*why),
        _ => None,
    });
    let refused: Vec<String> = went.iter().filter(|(_, how)| *how != Takeover::Done).map(|(key, _)| key.keys().replace("PrintScreen", "Print Screen")).collect();
    if let Some(why) = unnoted {
        let (body, click) = match why {
            // Nothing of Prism's is at fault here, so there's no file of its to point at.
            NotNoted::Unread => (
                format!("Windows wouldn't let {APP_NAME} read how they're set, so it left Windows' settings alone. Try again in Settings, under Shortcuts."),
                toast::Click::None,
            ),
            NotNoted::Unsaved => (
                format!("{APP_NAME} couldn't save a note of how Windows has them set, so it left Windows' settings alone. Check that its settings file can be written, then try again."),
                toast::Click::Reveal(with(|a| a.path.clone()).unwrap_or_default()),
            ),
        };
        toast::show_for(&format!("{} wasn't changed", refused.join(" or ")), &body, None, None, click, toast::ATTENTION_MS);
    } else if refused.is_empty() {
        toast::show(
            "Snipping Tool's shortcuts are now yours",
            "Win+Shift+S and Print Screen open Prism. Sign out and back in once so they also work over apps running as administrator.",
            None,
            None,
            toast::Click::None,
        );
    } else {
        toast::show(&format!("Couldn't take over {}", refused.join(" or ")), "Try again in Settings, under Shortcuts.", None, None, toast::Click::None);
    }
}

pub fn run(cmd: Command) {
    with(|a| a.reload_if_changed());
    let Some((hwnd, s)) = with(|a| (a.hwnd, a.settings.clone())) else { return };
    match cmd {
        Command::Region | Command::Text | Command::LastMarkup => {
            // The last region, if it's still on a screen; otherwise this is an ordinary capture.
            let preset = (cmd == Command::LastMarkup)
                .then_some(s.last_region)
                .flatten()
                .map(|[x, y, w, h]| IRect::new(x, y, w, h).intersect(&capture::virtual_screen()))
                .filter(|r| r.w >= 2 && r.h >= 2);
            toast::close();
            let opts = overlay::Options {
                mode: if cmd == Command::Text { Mode::Text } else { Mode::Capture },
                magnifier: s.magnifier,
                capture_cursor: s.capture_cursor && cmd != Command::Text,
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
                accent: crate::system::accent(s.accent, true),
            };
            if !overlay::open(hwnd, opts) {
                toast::show("Couldn't capture the screen", "Try again in a moment.", None, None, toast::Click::None);
            }
        }
        Command::Screen => {
            let p = crate::util::cursor_pos();
            let (l, t, r, b) = crate::util::monitor_rect(crate::util::monitor_at(p));
            capture_now(IRect::from_ltrb(l, t, r, b), &s);
        }
        Command::Last => {
            let last = s.last_region.map(|[x, y, w, h]| IRect::new(x, y, w, h).intersect(&capture::virtual_screen())).filter(|r| r.w >= 2 && r.h >= 2);
            match last {
                Some(rect) => capture_now(rect, &s),
                // Nothing captured yet, or it was on a monitor that's gone: choose one.
                None => run(Command::Region),
            }
        }
        Command::Settings => settings_win::open(hwnd, settings_win::PAGE_GENERAL),
        Command::Welcome => settings_win::open_welcome(),
        Command::Update => match crate::update::phase() {
            crate::update::Phase::Ready(_) => crate::update::install(),
            _ => crate::update::check_now(),
        },
        Command::Quit => unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        },
    }
}

/// Capture `rect` (screen coordinates) with no overlay, and copy or save it as Enter would.
fn capture_now(rect: IRect, s: &Settings) {
    toast::close();
    match capture::grab(rect, s.capture_cursor) {
        Some(img) => {
            let outcome = match s.enter_action {
                EnterAction::Copy => Outcome::Copy(img),
                EnterAction::Save => Outcome::Save(img),
                EnterAction::CopyAndSave => Outcome::CopyAndSave(img),
            };
            finish(Finished { outcome, tool: s.tool, style: s.style, screen_rect: Some(rect) });
        }
        None => toast::show("Couldn't capture the screen", "Try again in a moment.", None, None, toast::Click::None),
    }
}

/// Results from worker threads.
enum Job {
    /// The capture ready for the clipboard. None if there wasn't the memory for it.
    CopyReady { img: Image, picture: Option<clipboard::Picture>, thumb: Image, near: Option<IRect>, saved: Option<Result<Kept, String>> },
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

/// The folders to fall back on when a capture can't be saved in `tried`: the Screenshots folder
/// Windows gives everyone, then one beside Prism's settings.
fn spare_dirs(tried: &Path) -> Vec<PathBuf> {
    [crate::util::default_save_dir(), crate::util::data_dir_path().join(UNSAVED_FOLDER)].into_iter().filter(|dir| dir != tried).collect()
}

/// Save a capture's PNG where it's meant to go. If that can't be done, it goes into the first
/// of `spares` that will take it, so that it's on the disk rather than held only by a popup that
/// fades. The answer then says why it isn't where it was meant to be.
fn save_or_keep(png: &[u8], size: (u32, u32), to: &SaveTo, spares: impl FnOnce() -> Vec<PathBuf>) -> Result<Kept, String> {
    let (first, base) = match to {
        Ok(path) => {
            // Replacing a file that's there only once the new one is whole.
            let written = crate::util::write_atomic(path, png).map(|_| path.clone()).map_err(|e| format!("Can't write {}: {e}", path.display()));
            // In a spare folder it keeps the name the user gave it.
            (written, naming::sanitize_file_name(&path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()))
        }
        Err((dir, pattern)) => {
            let base = naming::format_name(pattern, crate::util::now_stamp(), size.0, size.1);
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
/// claimed by creating its file, which Windows lets only one taker do, so two captures finishing
/// in the same second can't both settle on a name and one overwrite the other. When every name
/// is taken that's reported: nothing already in the folder is ever written over.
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


fn spawn(main: SendHwnd, f: impl FnOnce() -> Job + Send + 'static) {
    let started = std::thread::Builder::new().name("shot-job".into()).spawn(move || {
        // A panic is in the crash file by now. Say so here, rather than never answering.
        let job = crate::crash::guard(f).unwrap_or(Job::Crashed);
        JOBS.post(main, WM_JOB_DONE, job);
    });
    if started.is_err() {
        toast::show("Couldn't finish the capture", "Windows wouldn't start the work. Try again.", None, None, toast::Click::None);
    }
}

/// Save `img` on a worker: to the file the user chose, or into the folder under a fresh name.
/// If that can't be done it's saved in a spare folder instead. Only if nowhere takes it does
/// the capture come back, with the reason.
fn save_job(main: SendHwnd, img: Image, to: SaveTo, near: Option<IRect>) {
    spawn(main, move || {
        let thumb = toast::thumbnail(&img, 240, 150);
        let tried = match &to {
            Ok(path) => path.parent().map(Path::to_path_buf).unwrap_or_default(),
            Err((dir, _)) => dir.clone(),
        };
        let result = prism_core::image::encode_png(&img).and_then(|png| save_or_keep(&png, (img.w, img.h), &to, || spare_dirs(&tried)));
        Job::Saved { result: result.map_err(|e| (e, img)), thumb, near }
    });
}

/// Where the Save As dialog starts, and the name it suggests, for a capture of this size.
pub fn save_as_suggestion(w: u32, h: u32) -> (PathBuf, String) {
    let pattern = with(|a| a.settings.file_name.clone()).unwrap_or_else(|| Settings::default().file_name);
    (current_save_dir(), naming::format_name(&pattern, crate::util::now_stamp(), w, h))
}

/// A capture that couldn't be saved where it was meant to go: ask where to put it instead. The
/// popup that says it couldn't be saved does this when clicked. Cancelling keeps the offer up.
pub fn save_elsewhere(img: std::rc::Rc<Image>, near: Option<IRect>) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let (dir, name) = save_as_suggestion(img.w, img.h);
    // Its own window rather than one owned by the hidden main window, so it comes to the front.
    match system::save_dialog(None, &dir, &name) {
        Some(path) => {
            let img = std::rc::Rc::try_unwrap(img).unwrap_or_else(|shared| (*shared).clone());
            save_job(SendHwnd::new(hwnd), img, Ok(path), near);
        }
        None => offer_to_save_elsewhere("Not saved yet \u{00B7} click to choose where", "The capture is kept while this is showing.", img, near),
    }
}

fn offer_to_save_elsewhere(title: &str, body: &str, img: std::rc::Rc<Image>, near: Option<IRect>) {
    let thumb = toast::thumbnail(&img, 240, 150);
    if !toast::show_for(title, body, Some(&thumb), near, toast::Click::SaveElsewhere(img.clone(), near), toast::ATTENTION_MS) {
        // Windows wouldn't show it, so nobody can choose: keep it where it can be found.
        let pattern = with(|a| a.settings.file_name.clone()).unwrap_or_else(|| Settings::default().file_name);
        let folder = crate::util::data_dir_path().join(UNSAVED_FOLDER);
        let kept = prism_core::image::encode_png(&img).and_then(|png| save_or_keep(&png, (img.w, img.h), &Err((folder, pattern)), Vec::new));
        crate::util::log(&format!("kept without a popup: {kept:?}"));
    }
}

fn finish(done: Finished) {
    // Remember where a capture was taken, for capturing the same region again.
    let region = done.screen_rect.filter(|_| !matches!(done.outcome, Outcome::Cancel | Outcome::Color(_))).map(|r| [r.x, r.y, r.w, r.h]);
    let Some((hwnd, dir, pattern, save_copies)) = with(|a| {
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
        (a.hwnd, a.save_dir(), a.settings.file_name.clone(), a.settings.save_copies)
    }) else {
        return;
    };
    let main = SendHwnd::new(hwnd);
    let near = done.screen_rect;
    match done.outcome {
        Outcome::Cancel => {}
        Outcome::Copy(img) => copy_job(main, img, save_copies, dir, pattern, near),
        Outcome::CopyAndSave(img) => copy_job(main, img, true, dir, pattern, near),
        Outcome::Save(img) => save_job(main, img, Err((dir, pattern)), near),
        Outcome::SaveTo(img, path) => save_job(main, img, Ok(path), near),
        Outcome::Ocr(img) => spawn(main, move || Job::Ocr { result: crate::ocr::recognize(&img), near }),
        Outcome::Color(c) => {
            let hex = format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b);
            clipboard::set_text(hwnd, &hex);
            notify(&format!("Copied {hex}"), &format!("rgb({}, {}, {})", c.r, c.g, c.b), None, near, toast::Click::None);
        }
    }
}

/// Encode once on a worker; the PNG goes on the clipboard and, if asked, to a file.
fn copy_job(main: SendHwnd, img: Image, save: bool, dir: PathBuf, pattern: String, near: Option<IRect>) {
    spawn(main, move || {
        // The PNG takes longest: the rest is done beside it.
        let (png, thumb, picture) = std::thread::scope(|scope| {
            let rest = scope.spawn(|| (toast::thumbnail(&img, 240, 150), clipboard::Picture::new(&img)));
            let png = prism_core::image::encode_png(&img);
            let (thumb, picture) = rest.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (png, thumb, picture)
        });
        let size = (img.w, img.h);
        let picture = match (&png, picture) {
            (Ok(png), Some(picture)) => Some(picture.with_png(png)),
            (_, picture) => picture,
        };
        let saved = save.then(|| match &png {
            Ok(png) => save_or_keep(png, size, &Err((dir.clone(), pattern)), || spare_dirs(&dir)),
            Err(e) => Err(e.clone()),
        });
        Job::CopyReady { img, picture, thumb, near, saved }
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
    let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
    toast::show_for(title, &format!("{why} It's in {folder} instead."), Some(thumb), near, toast::Click::Reveal(path), toast::ATTENTION_MS);
}

/// What to do about a capture the clipboard wouldn't take.
#[derive(Debug, PartialEq)]
enum NotCopied {
    /// It's nowhere else: hold on to it and offer to save it.
    Offer { title: &'static str, body: String },
    /// It was saved as well, so say where.
    Kept { path: PathBuf, body: String },
}

fn not_copied(why: &str, saved: Option<Result<Kept, String>>) -> NotCopied {
    match saved {
        None => NotCopied::Offer { title: "Couldn't copy \u{00B7} click to save", body: why.to_string() },
        Some(Err(e)) => NotCopied::Offer { title: "Couldn't copy or save", body: format!("Click to choose where to save it. {e}") },
        Some(Ok(Kept { path, instead_of })) => {
            let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
            let body = format!("Click to show it. {} It's in {folder}.", instead_of.as_deref().unwrap_or(why));
            NotCopied::Kept { path, body }
        }
    }
}

fn job_done(job: Job) {
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    match job {
        Job::CopyReady { img, picture, thumb, near, saved } => {
            let why = if picture.is_some() { "Another app may be holding the clipboard." } else { "There isn't enough memory to copy the picture." };
            let ok = picture.is_some_and(|picture| clipboard::set_image(hwnd, picture));
            match (ok, saved) {
                (false, saved) => match not_copied(why, saved) {
                    NotCopied::Offer { title, body } => offer_to_save_elsewhere(title, &body, std::rc::Rc::new(img), near),
                    NotCopied::Kept { path, body } => {
                        toast::show_for("Saved, but not copied", &body, Some(&thumb), near, toast::Click::Reveal(path), toast::ATTENTION_MS);
                    }
                },
                (true, Some(Ok(Kept { path, instead_of: None }))) => {
                    notify("Copied and saved · click to show", &file_label(&path), Some(&thumb), near, toast::Click::Reveal(path))
                }
                (true, Some(Ok(Kept { path, instead_of: Some(why) }))) => {
                    saved_elsewhere("Copied, and saved somewhere else · click to show", &why, path, &thumb, near)
                }
                (true, Some(Err(e))) => toast::show("Copied, but not saved", &e, Some(&thumb), near, toast::Click::None),
                (true, None) => notify("Copied to clipboard", "Paste it anywhere with Ctrl+V", Some(&thumb), near, toast::Click::None),
            }
        }
        Job::Saved { result: Ok(Kept { path, instead_of: None }), thumb, near } => {
            notify("Saved · click to show", &file_label(&path), Some(&thumb), near, toast::Click::Reveal(path));
        }
        Job::Saved { result: Ok(Kept { path, instead_of: Some(why) }), thumb, near } => {
            saved_elsewhere("Saved somewhere else · click to show", &why, path, &thumb, near);
        }
        Job::Saved { result: Err((e, img)), thumb, near } => {
            // Nowhere would take it, the spare folders included. It's held by the popup for as
            // long as that shows, and a click saves it somewhere of the user's choosing.
            drop(thumb);
            offer_to_save_elsewhere("Couldn't save \u{00B7} click to choose where", &e, std::rc::Rc::new(img), near);
        }
        Job::Crashed => crate::crash::report("The capture"),
        Job::Ocr { result: Ok(text), near } if text.trim().is_empty() => {
            toast::show("No text found", "Try a larger selection, or text with more contrast.", None, near, toast::Click::None);
        }
        Job::Ocr { result: Ok(text), near } => {
            if clipboard::set_text(hwnd, &text) {
                let lines = text.lines().count();
                let title = if lines == 1 { "Copied text".to_string() } else { format!("Copied {lines} lines of text") };
                notify(&title, &text, None, near, toast::Click::None);
            } else {
                toast::show("Couldn't copy", "Another app is holding the clipboard. Try again.", None, near, toast::Click::None);
            }
        }
        Job::Ocr { result: Err(e), near } => toast::show("Couldn't read text", &e, None, near, toast::Click::None),
    }
}

fn file_label(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn on_menu() {
    let Some((hwnd, hotkeys)) = with(|a| {
        a.reload_if_changed();
        let s = &a.settings.hotkeys;
        // The menu has room for the main shortcut only.
        (a.hwnd, [region_key_list(&a.settings).into_iter().next().unwrap_or_default(), s.screen.clone(), s.text.clone()])
    }) else {
        return;
    };
    let ready = match crate::update::phase() {
        crate::update::Phase::Ready(v) => Some(v),
        _ => None,
    };
    let Some(choice) = tray::show_menu(hwnd, &hotkeys, ready.as_deref()) else { return };
    use tray::Choice as C;
    match choice {
        // Let the menu fade out before freezing the screen.
        C::Region => start_delayed(Command::Region),
        C::Screen => start_delayed(Command::Screen),
        C::Text => start_delayed(Command::Text),
        C::OpenFolder => {
            if let Some(dir) = with(|a| a.save_dir()) {
                let _ = std::fs::create_dir_all(&dir);
                crate::util::shell_open(&dir);
            }
        }
        C::Settings => settings_win::open(hwnd, settings_win::PAGE_GENERAL),
        C::Quit => run(Command::Quit),
        C::Update => crate::update::install(),
    }
}

thread_local! {
    static PENDING: RefCell<Option<Command>> = const { RefCell::new(None) };
}

/// Runs `cmd` in a moment, once a menu or window that's closing is off the screen.
pub fn run_soon(cmd: Command) {
    start_delayed(cmd);
}

fn start_delayed(cmd: Command) {
    PENDING.with(|p| *p.borrow_mut() = Some(cmd));
    if let Some(hwnd) = with(|a| a.hwnd) {
        unsafe {
            SetTimer(Some(hwnd), TRAY_CLICK_TIMER, 180, None);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match crate::crash::guard(|| unsafe { handle_message(hwnd, msg, wp, lp) }) {
        Some(result) => result,
        None => {
            // Whatever that message was for is lost. The tray icon, the shortcuts and anything
            // else that's open carry on, and nothing was closed: it's said as it is.
            crate::crash::report_caught();
            LRESULT(0)
        }
    }
}

unsafe fn handle_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HK_REGION | HK_PRINT_SCREEN => run(Command::Region),
                    HK_SCREEN => run(Command::Screen),
                    HK_TEXT => run(Command::Text),
                    HK_LAST => run(Command::Last),
                    HK_LAST_MARKUP => run(Command::LastMarkup),
                    HK_SNIP if with(|a| a.settings.take_win_shift_s).unwrap_or(false) => {
                        // Releasing Win after a hotkey can still open the Start menu.
                        keyhook::mask_start_menu();
                        run(Command::Region);
                    }
                    // Win+Shift+S was given back, and Explorer hasn't taken these again yet.
                    HK_SNIP => crate::util::shell_open(Path::new("ms-screenclip:")),
                    HK_SEARCH => keyhook::open_windows_search(),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TRAY => {
                match (lp.0 & 0xFFFF) as u32 {
                    WM_LBUTTONUP => start_delayed(Command::Region),
                    WM_RBUTTONUP | WM_CONTEXTMENU => on_menu(),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == crate::update::CHECK_TIMER || wp.0 == crate::update::PROMPT_TIMER => {
                crate::update::on_timer(wp.0);
                LRESULT(0)
            }
            crate::update::WM_UPDATE => {
                crate::update::on_message();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == PRINT_SCREEN_TIMER => {
                let left = PRINT_SCREEN_LEFT.with(|left| left.replace(left.get().saturating_sub(1)));
                if left <= 1 {
                    let _ = KillTimer(Some(hwnd), PRINT_SCREEN_TIMER);
                }
                with(|a| a.hold_print_screen());
                LRESULT(0)
            }
            WM_TIMER if wp.0 == UNREAD_TIMER => {
                let unread = with(|a| {
                    a.reload_if_changed();
                    a.unread
                });
                if unread != Some(true) {
                    let _ = KillTimer(Some(hwnd), UNREAD_TIMER);
                    settings_read_at_last();
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TRAY_CLICK_TIMER => {
                let _ = KillTimer(Some(hwnd), TRAY_CLICK_TIMER);
                if let Some(c) = PENDING.with(|p| p.borrow_mut().take()) {
                    run(c);
                }
                LRESULT(0)
            }
            WM_OVERLAY_DONE => {
                if let Some(done) = FINISHED.take() {
                    finish(done);
                }
                LRESULT(0)
            }
            WM_JOB_DONE => {
                if let Some(job) = JOBS.take() {
                    job_done(job);
                }
                LRESULT(0)
            }
            WM_COPYDATA => {
                let cds = &*(lp.0 as *const COPYDATASTRUCT);
                if cds.dwData == COPYDATA_TAG && !cds.lpData.is_null() {
                    let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                    let text = String::from_utf8_lossy(bytes).into_owned();
                    // Run after returning, so the sender isn't blocked while the overlay opens.
                    if let Some(cmd) = Command::parse(&text) {
                        PENDING.with(|p| *p.borrow_mut() = Some(cmd));
                        SetTimer(Some(hwnd), TRAY_CLICK_TIMER, 1, None);
                    }
                    return LRESULT(1);
                }
                LRESULT(0)
            }
            WM_SNIP_KEY => {
                run(Command::Region);
                LRESULT(0)
            }
            WM_DESTROY => {
                settings_win::close();
                tray::remove(hwnd, WM_TRAY);
                release_all(hwnd);
                toast::close();
                PostQuitMessage(0);
                LRESULT(0)
            }
            m if m != 0 && Some(m) == with(|a| a.taskbar_created) => {
                // Explorer restarted: put the icon back. It has now read whether to leave the
                // Win+S keys alone, so Win+Shift+S may be a hotkey Prism can take at last.
                if let Some(tip) = with(|a| tray_tip(&a.settings)) {
                    tray::add(hwnd, WM_TRAY, &tip);
                }
                with(|a| a.take_win_keys());
                settings_win::refresh();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prism_core::settings::KeysBefore;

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
        let spares = spare_dirs(&crate::util::default_save_dir());
        assert!(!spares.contains(&crate::util::default_save_dir()));
        assert!(spares.iter().any(|dir| dir.ends_with(UNSAVED_FOLDER)));
        assert_eq!(spare_dirs(Path::new("Z:\\somewhere else")).len(), 2);
    }

    fn app(path: PathBuf, settings: Settings) -> App {
        App { hwnd: HWND::default(), settings, path, mtime: None, writable: true, unread: false, taskbar_created: 0 }
    }

    #[test]
    fn a_settings_file_that_cannot_be_read_is_left_alone_until_it_can_be() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = Folder::new("unread");
        let path = dir.0.join("settings.json");
        let theirs = Settings { file_name: "theirs".into(), ..Settings::default() }.to_json();
        std::fs::write(&path, &theirs).unwrap();
        let mut a = app(path.clone(), Settings::default());
        // Another program has the file, and shares it with nobody.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        a.reload_if_changed();
        assert!(a.unread && !a.writable);
        assert_eq!(a.save_settings(), Saved::CouldNotRead);
        drop(held);
        // Still not written over, even now that it could be.
        assert_eq!(a.save_settings(), Saved::CouldNotRead);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        // The file hasn't changed, and is read all the same.
        a.reload_if_changed();
        assert!(!a.unread && a.writable);
        assert_eq!(a.settings.file_name, "theirs");
        assert_eq!(a.save_settings(), Saved::Yes);

        // Written in another encoding: there, but not to be written over. Gone: free to write.
        std::fs::write(&path, [0xFF, 0xFE, b'{', 0, b'}', 0]).unwrap();
        a.mtime = None;
        a.reload_if_changed();
        assert_eq!(a.save_settings(), Saved::FileHasError);
        std::fs::remove_file(&path).unwrap();
        a.reload_if_changed();
        assert_eq!(a.save_settings(), Saved::Yes);
        toast::close();
    }

    #[test]
    fn a_file_broken_since_it_was_read_is_not_written_over() {
        let dir = Folder::new("broken-since");
        let path = dir.0.join("settings.json");
        let mut a = app(path.clone(), Settings::default());
        assert_eq!(a.save_settings(), Saved::Yes);
        // By hand, with a slip, while Prism has the settings in use.
        std::fs::write(&path, "{ \"file_name\": \"theirs\" ").unwrap();
        a.mtime = a.mtime.map(|then| then - std::time::Duration::from_secs(1));
        assert_eq!(a.save_settings(), Saved::FileHasError);
        assert!(std::fs::read_to_string(&path).unwrap().contains("theirs"));
    }

    #[test]
    fn what_to_say_of_a_capture_the_clipboard_will_not_take() {
        let busy = "Another app is holding the clipboard.";
        assert!(matches!(not_copied(busy, None), NotCopied::Offer { body, .. } if body == busy));
        assert!(matches!(not_copied(busy, Some(Err("Disk full.".into()))), NotCopied::Offer { body, .. } if body.ends_with("Disk full.")));
        let path = PathBuf::from("C:\\Shots\\one.png");
        let kept = not_copied(busy, Some(Ok(Kept { path: path.clone(), instead_of: None })));
        assert_eq!(kept, NotCopied::Kept { path, body: format!("Click to show it. {busy} It's in C:\\Shots.") });
    }

    #[test]
    fn how_windows_was_set_is_on_the_disk_before_its_keys_are_taken() {
        let dir = Folder::new("note");
        let path = dir.0.join("settings.json");
        let mut a = app(path.clone(), Settings { take_win_shift_s: true, ..Settings::default() });
        assert_eq!(a.note_key_before(WindowsKey::WinShiftS), Ok(()));
        let noted = a.settings.keys_before.expect("a note");
        assert!(noted.holds(WindowsKey::WinShiftS) && !noted.holds(WindowsKey::PrintScreen), "only the key that's taken");
        // It's what the uninstaller would find if Prism stopped right now.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(keys_held(&on_disk).flatten().and_then(|settings| settings.keys_before), Some(noted));

        // Taken again, as on every start, the first note stands: by then Windows is as Prism
        // set it, which is not what to put back.
        let first = KeysBefore { win_s_off: !noted.win_s_off, ..noted };
        a.settings.keys_before = Some(first);
        assert_eq!(a.note_key_before(WindowsKey::WinShiftS), Ok(()));
        assert_eq!(a.settings.keys_before, Some(first));

        // Print Screen taken later adds to the note, and leaves what it said of the other key.
        assert_eq!(a.note_key_before(WindowsKey::PrintScreen), Ok(()));
        let both = a.settings.keys_before.expect("a note");
        assert!(both.holds(WindowsKey::WinShiftS) && both.holds(WindowsKey::PrintScreen));
        assert_eq!(both.without(WindowsKey::PrintScreen), Some(first));
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(keys_held(&on_disk).flatten().and_then(|settings| settings.keys_before), Some(both));
    }

    #[test]
    fn a_second_key_that_cannot_be_noted_leaves_the_first_ones_note() {
        let dir = Folder::new("second-note");
        let first = KeysBefore { win_s_off: true, win_s_held: true, ..KeysBefore::default() };
        let mut a = app(dir.0.join("no such folder").join("settings.json"), Settings { take_win_shift_s: true, take_print_screen: true, keys_before: Some(first), ..Settings::default() });
        assert_eq!(a.note_key_before(WindowsKey::PrintScreen), Err(NotNoted::Unsaved));
        assert_eq!(a.settings.keys_before, Some(first));
    }

    #[test]
    fn a_key_with_no_note_is_not_answered_to() {
        let mut s = Settings { take_win_shift_s: true, take_print_screen: true, ..Settings::default() };
        assert!(!WindowsKey::ALL.into_iter().any(|key| has_key(&s, key)), "nothing noted");
        s.keys_before = KeysBefore::ASSUMED.without(WindowsKey::PrintScreen);
        assert!(has_key(&s, WindowsKey::WinShiftS) && !has_key(&s, WindowsKey::PrintScreen));
        s.take_win_shift_s = false;
        assert!(!has_key(&s, WindowsKey::WinShiftS), "switched off");
    }

    #[test]
    fn only_the_keys_switched_on_open_a_capture() {
        let own = Settings::default().hotkeys.region;
        let list = |win: bool, print: bool| region_key_list(&Settings { take_win_shift_s: win, take_print_screen: print, ..Settings::default() });
        assert_eq!(list(false, false), std::slice::from_ref(&own));
        assert_eq!(list(true, false), ["Win+Shift+S".to_string(), own.clone()]);
        assert_eq!(list(false, true), ["PrintScreen".to_string(), own.clone()]);
        assert_eq!(list(true, true), ["Win+Shift+S".to_string(), "PrintScreen".to_string(), own]);
    }

    #[test]
    fn keys_are_not_taken_when_the_note_cannot_be_saved() {
        // Nowhere to write it. What's said is that it couldn't be saved, which is the file's
        // doing and not Windows'.
        let dir = Folder::new("no-note");
        let mut a = app(dir.0.join("no such folder").join("settings.json"), Settings { take_win_shift_s: true, ..Settings::default() });
        assert_eq!(a.note_key_before(WindowsKey::WinShiftS), Err(NotNoted::Unsaved));
        assert_eq!(a.settings.keys_before, None, "nothing was taken, so there's nothing to put back");
        // A settings file with an error in it is left as its owner wrote it, so there's nowhere
        // for the note to go either.
        let mut a = app(dir.0.join("settings.json"), Settings { take_win_shift_s: true, ..Settings::default() });
        a.writable = false;
        assert_eq!(a.note_key_before(WindowsKey::WinShiftS), Err(NotNoted::Unsaved));
        assert_eq!(a.settings.keys_before, None);
        assert!(!dir.0.join("settings.json").exists());
    }

    #[test]
    fn settings_that_cannot_be_read_are_not_taken_for_holding_no_keys() {
        // Broken: there's no telling, which the uninstaller has to hear.
        assert!(keys_held("{ nope").is_none());
        // Never took them.
        assert_eq!(keys_held(&Settings::default().to_json()), Some(None));
        assert_eq!(keys_held(r#"{"schema_version": 3, "take_win_shift_s": true}"#), Some(None), "the switch is on, but nothing was taken yet");
        // Took them, and noted how Windows was set.
        let held = Settings { take_win_shift_s: true, take_print_screen: true, keys_before: Some(KeysBefore::ASSUMED), ..Settings::default() };
        assert_eq!(keys_held(&held.to_json()), Some(Some(held)));
        // A file from before the note was kept counts as holding them.
        let old = keys_held(r#"{"schema_version": 1, "replace_snipping": true}"#).flatten();
        assert!(old.is_some_and(|settings| settings.keys_before.is_some()));
    }

    #[test]
    fn a_hand_back_that_did_not_go_through_is_still_owed() {
        let note = Some(KeysBefore::ASSUMED);
        // Turned off with the note still held: Windows refused, or Prism stopped part-way. It
        // survives being saved and read, so the next start finds it. The other key, still on,
        // isn't owed.
        let stuck = Settings { take_win_shift_s: true, take_print_screen: false, keys_before: note, ..Settings::default() };
        let Loaded::Ok(read) = Settings::load(Some(&stuck.to_json())) else { panic!("it reads back") };
        for settings in [&stuck, &read] {
            assert!(hand_back_owed(settings, WindowsKey::PrintScreen));
            assert!(!hand_back_owed(settings, WindowsKey::WinShiftS));
        }
        // Once it's back, nothing is, and nor is it for keys never taken.
        let back = Settings { keys_before: KeysBefore::ASSUMED.without(WindowsKey::PrintScreen), ..stuck };
        for key in WindowsKey::ALL {
            assert!(!hand_back_owed(&back, key));
            assert!(!hand_back_owed(&Settings::default(), key));
        }
    }

    #[test]
    fn keys_windows_never_had_are_not_passed_on_to_it() {
        // Windows had Win+Shift+S and Win+S before Prism: once they're given back, Prism passes
        // them on until Explorer has them again.
        assert!(passes_keys_on(Some(KeysBefore { win_s_held: true, ..KeysBefore::default() })));
        assert!(passes_keys_on(Some(KeysBefore::ASSUMED)));
        // Explorer had been told to leave them alone before Prism came. They did nothing then,
        // and do nothing again.
        assert!(!passes_keys_on(Some(KeysBefore { win_s_off: true, win_s_held: true, ..KeysBefore::default() })));
        // Nothing noted is nothing taken: as it always was.
        assert!(passes_keys_on(None));
    }
}
