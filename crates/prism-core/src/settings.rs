//! Settings: one JSON file. Unknown fields are ignored and missing fields take their defaults,
//! so older and newer files both load.

use crate::color::Rgba;
use crate::doc::{Style, Tool, ToolKeys};
use serde::{Deserialize, Serialize};

/// 2 added `keys_before`. A file from version 1 with Replace Snipping Tool on had taken the keys
/// without noting how Windows was set: see `Settings::sanitize`. 3 turned that one switch into
/// one for each key.
pub const SCHEMA_VERSION: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnterAction {
    /// Copy the image to the clipboard.
    #[default]
    Copy,
    /// Save it to the screenshot folder.
    Save,
    /// Both.
    CopyAndSave,
}

/// Which key finishes a capture, doing `enter_action`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FinishKey {
    /// Enter finishes and Esc cancels.
    #[default]
    Enter,
    /// Esc finishes once a region is chosen; before that it still cancels. Enter does nothing.
    Escape,
    /// Either key finishes.
    Both,
}

/// When choosing a region finishes the capture at once, skipping the toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QuickFinish {
    /// Never: the toolbar always opens.
    Off,
    /// When Shift is held as the mouse button is let go.
    #[default]
    Shift,
    Ctrl,
    Alt,
    /// Every time: the toolbar never opens, so there's no marking up.
    Always,
}

/// Which corner, or edge middle, of the screen popups appear in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PopupPosition {
    #[default]
    BottomRight,
    BottomCenter,
    BottomLeft,
    TopRight,
    TopCenter,
    TopLeft,
}

/// Where the editing toolbar sits around a chosen region. If there's no room there, it moves to
/// the opposite side, then inside the region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolbarPlace {
    #[default]
    BelowRight,
    BelowCenter,
    BelowLeft,
    AboveRight,
    AboveCenter,
    AboveLeft,
    /// Standing up along the left edge.
    Left,
    /// Standing up along the right edge.
    Right,
}

/// The colour Prism picks out the chosen thing in: switches, the chosen tool, the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    /// The accent colour set in Windows.
    #[default]
    Windows,
    /// Prism's own violet, from its icon.
    Violet,
}

/// How much freehand strokes, from Draw and the highlighter, are smoothed as they're drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Smoothing {
    /// The stroke follows the pointer exactly.
    Off,
    Light,
    #[default]
    Medium,
    Strong,
}

impl Smoothing {
    /// How far along the pointer's path, either way, each point of a stroke is averaged over:
    /// the Gaussian's sigma, in pixels at 100% scale. See `steady.rs`.
    pub fn sigma(self) -> f32 {
        match self {
            Smoothing::Off => 0.0,
            Smoothing::Light => 4.0,
            Smoothing::Medium => 8.0,
            Smoothing::Strong => 13.0,
        }
    }
}

impl FinishKey {
    pub fn enter(self) -> bool {
        matches!(self, FinishKey::Enter | FinishKey::Both)
    }
    pub fn escape(self) -> bool {
        matches!(self, FinishKey::Escape | FinishKey::Both)
    }
}

/// The two keys Windows gives to Snipping Tool, which Prism can have instead. Each is taken and
/// given back on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowsKey {
    WinShiftS,
    PrintScreen,
}

impl WindowsKey {
    /// In the order they're offered.
    pub const ALL: [WindowsKey; 2] = [WindowsKey::WinShiftS, WindowsKey::PrintScreen];

    /// The key as shortcuts are written.
    pub fn keys(self) -> &'static str {
        match self {
            WindowsKey::WinShiftS => "Win+Shift+S",
            WindowsKey::PrintScreen => "PrintScreen",
        }
    }
}

/// How Windows' own shortcut settings were before Prism took Snipping Tool's keys, so handing
/// them back, or uninstalling, leaves Windows as it was found rather than at its defaults.
/// Each key has its own part, which only means something while that key is held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysBefore {
    /// Windows' "Use the Print screen key to open Snipping Tool" setting: its value, or `None`
    /// if it had never been set.
    pub print_screen: Option<u32>,
    /// Whether Explorer was already leaving the Win+S shortcuts alone.
    pub win_s_off: bool,
    /// Whether Prism holds Print Screen, so `print_screen` is to be put back. A note from before
    /// the keys could be taken separately doesn't say, and was always for both.
    #[serde(default = "yes")]
    pub print_screen_held: bool,
    /// Whether Prism holds the Win+S shortcuts, so `win_s_off` is to be put back.
    #[serde(default = "yes")]
    pub win_s_held: bool,
}

impl KeysBefore {
    /// What versions before 2 put back, having noted nothing: Print Screen opens Snipping Tool,
    /// and Explorer has its Win+S shortcuts.
    pub const ASSUMED: KeysBefore = KeysBefore { print_screen: Some(1), win_s_off: false, print_screen_held: true, win_s_held: true };

    pub fn holds(&self, key: WindowsKey) -> bool {
        match key {
            WindowsKey::WinShiftS => self.win_s_held,
            WindowsKey::PrintScreen => self.print_screen_held,
        }
    }

    /// The note once `key` has been given back: `None` when that was the last one held.
    pub fn without(mut self, key: WindowsKey) -> Option<KeysBefore> {
        match key {
            WindowsKey::WinShiftS => (self.win_s_held, self.win_s_off) = (false, false),
            WindowsKey::PrintScreen => (self.print_screen_held, self.print_screen) = (false, None),
        }
        (self.win_s_held || self.print_screen_held).then_some(self)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Region capture. Clicking without dragging takes the window under the cursor. Win+Shift+S
    /// and Print Screen capture a region too while `take_win_shift_s` and `take_print_screen` are
    /// on, so this is a shortcut of the user's own on top of those.
    pub region: String,
    /// Only read from older files, where `region` was Print Screen and this was a second
    /// shortcut. `sanitize` moves it into `region`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub region_alt: String,
    /// The whole monitor under the cursor.
    pub screen: String,
    /// Select a region and copy its text.
    pub text: String,
    /// Capture the last region again, straight away.
    pub last: String,
    /// Open the last region again, chosen and ready to mark up.
    pub last_markup: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys { region: "Ctrl+Alt+S".into(), region_alt: String::new(), screen: "Shift+PrintScreen".into(), text: "Ctrl+PrintScreen".into(), last: "Ctrl+Alt+O".into(), last_markup: "Ctrl+Alt+Shift+O".into() }
    }
}

/// Whether a shortcut is Print Screen on its own, however it's written.
pub fn is_print_screen(keys: &str) -> bool {
    let k: String = keys.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    matches!(k.as_str(), "printscreen" | "prtsc" | "prtscn" | "printscrn" | "snapshot")
}

impl Hotkeys {
    /// Older files kept Print Screen as the region shortcut and the user's own as a second one.
    /// Print Screen now has `take_print_screen`, so the second one becomes the shortcut.
    fn upgrade(&mut self) {
        if is_print_screen(&self.region) || self.region.trim().is_empty() {
            self.region = std::mem::take(&mut self.region_alt);
        }
        self.region_alt.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    pub hotkeys: Hotkeys,
    /// Folder for saved captures. Empty means the system's Screenshots folder.
    pub save_dir: String,
    /// File name pattern without extension. See `naming.rs` for the placeholders.
    pub file_name: String,
    /// What Enter does in the overlay. Ctrl+C always copies and Ctrl+S always saves.
    pub enter_action: EnterAction,
    /// Letting go of a new region with this key held finishes straight away, doing
    /// `enter_action`.
    pub quick_finish: QuickFinish,
    /// Which key does `enter_action`: Enter, Esc or both.
    pub finish_key: FinishKey,
    /// A tool to pick up as soon as a region is chosen, so drawing can start straight away.
    /// None keeps Select.
    pub auto_tool: Option<Tool>,
    /// The letter that picks each tool in the editor, where it differs from the default.
    pub tool_keys: ToolKeys,
    /// Also save every copied capture to the folder, so nothing copied is ever lost.
    pub save_copies: bool,
    /// Keep the screen running while a region is chosen, and capture it when you let go.
    /// Off freezes the screen the moment the shortcut is pressed.
    pub live_capture: bool,
    /// The last region captured, in screen coordinates (x, y, width, height), for capturing it
    /// again.
    pub last_region: Option<[i32; 4]>,
    /// Magnifier with the pixel colour next to the cursor while selecting.
    pub magnifier: bool,
    /// Include the mouse pointer in captures.
    pub capture_cursor: bool,
    /// Notification after saving or copying.
    pub notify: bool,
    /// Where on the screen popups appear.
    pub popup_position: PopupPosition,
    /// Where the editing toolbar sits around the region.
    pub toolbar_place: ToolbarPlace,
    /// Last-used tool and style, restored next time.
    pub tool: Tool,
    pub style: Style,
    /// The colour every capture starts with. None carries on with the last one used.
    pub start_color: Option<Rgba>,
    /// The size every capture starts with. None carries on with the last one used.
    pub start_width: Option<f32>,
    /// How much freehand strokes are smoothed.
    pub smoothing: Smoothing,
    pub palette: Vec<Rgba>,
    /// Whether the user was already asked about taking Snipping Tool's keys over,
    /// so they're asked once, not on every start.
    pub printscreen_prompted: bool,
    /// Only read from files before version 3, where one switch took both of Snipping Tool's keys.
    /// `sanitize` turns it into the two below.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replace_snipping: bool,
    /// Take Win+Shift+S from Snipping Tool for this app. Turning it off gives it back.
    pub take_win_shift_s: bool,
    /// Take Print Screen from Snipping Tool for this app. Turning it off gives it back.
    pub take_print_screen: bool,
    /// While `take_win_shift_s` is on, Win+S opens Windows Search. Taking Win+Shift+S from
    /// Windows turns off Win+S along with it, so Prism opens Search itself unless this is off.
    pub win_s_search: bool,
    /// Set while Prism holds either of Snipping Tool's keys: how Windows was set before it took them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys_before: Option<KeysBefore>,
    /// The welcome has been seen, so it doesn't open again. A settings file from before the
    /// welcome existed counts as seen: only someone new gets it.
    #[serde(default = "yes")]
    pub onboarded: bool,
    /// Look for a new version on start and once a day, download it in the background and offer
    /// to install it.
    pub check_updates: bool,
    pub accent: Accent,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            schema_version: SCHEMA_VERSION,
            hotkeys: Hotkeys::default(),
            save_dir: String::new(),
            file_name: "Screenshot {date} {time}".into(),
            enter_action: EnterAction::Copy,
            quick_finish: QuickFinish::Shift,
            finish_key: FinishKey::Enter,
            auto_tool: None,
            tool_keys: ToolKeys::default(),
            save_copies: false,
            live_capture: false,
            last_region: None,
            magnifier: true,
            capture_cursor: false,
            notify: true,
            popup_position: PopupPosition::BottomRight,
            toolbar_place: ToolbarPlace::BelowRight,
            tool: Tool::Rect,
            style: Style::default(),
            start_color: None,
            start_width: None,
            smoothing: Smoothing::Medium,
            palette: Rgba::DEFAULT_PALETTE.to_vec(),
            printscreen_prompted: false,
            replace_snipping: false,
            take_win_shift_s: false,
            take_print_screen: false,
            win_s_search: true,
            keys_before: None,
            onboarded: false,
            check_updates: true,
            accent: Accent::Windows,
        }
    }
}

/// How loading went, so the host can tell the user instead of silently resetting.
#[derive(Debug, PartialEq)]
pub enum Loaded {
    Ok(Settings),
    /// No file yet: defaults, and the host should write them.
    Missing(Settings),
    /// The file didn't parse. Defaults are used and the file is left alone so nothing the user
    /// wrote is lost; the host should not overwrite it.
    Invalid(Settings, String),
    /// There's a file, but it couldn't be read: another program has it locked, or this user may
    /// not open it. Nothing is known of what it says, so the host should not overwrite it, and
    /// should try again. Only [`Settings::read`] gives this.
    Unreadable(Settings, String),
}

impl Settings {
    /// The style a new capture starts with: the last one used, with the chosen colour and size.
    pub fn starting_style(&self) -> Style {
        Style { color: self.start_color.unwrap_or(self.style.color), width: self.start_width.unwrap_or(self.style.width), ..self.style }
    }

    /// Whether Prism is to have one of Snipping Tool's keys.
    pub fn takes(&self, key: WindowsKey) -> bool {
        match key {
            WindowsKey::WinShiftS => self.take_win_shift_s,
            WindowsKey::PrintScreen => self.take_print_screen,
        }
    }

    pub fn set_takes(&mut self, key: WindowsKey, on: bool) {
        match key {
            WindowsKey::WinShiftS => self.take_win_shift_s = on,
            WindowsKey::PrintScreen => self.take_print_screen = on,
        }
    }

    pub fn load(text: Option<&str>) -> Loaded {
        let Some(text) = text else { return Loaded::Missing(Settings::default()) };
        match serde_json::from_str::<Settings>(text) {
            Ok(mut s) => {
                s.sanitize();
                Loaded::Ok(s)
            }
            Err(e) => Loaded::Invalid(Settings::default(), e.to_string()),
        }
    }

    /// Read and load the settings file, with `load` making sense of its text. Only a file that
    /// isn't there is [`Loaded::Missing`]. One that can't be read is tried `tries` times, a
    /// twentieth of a second apart, as a lock is often let go of at once.
    pub fn read(path: &std::path::Path, tries: u32, load: impl Fn(Option<&str>) -> Loaded) -> Loaded {
        let mut tried = 1;
        let bytes = loop {
            match std::fs::read(path) {
                Ok(bytes) => break bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return load(None),
                Err(e) if tried >= tries => return Loaded::Unreadable(Settings::default(), e.to_string()),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
            tried += 1;
        };
        match std::str::from_utf8(&bytes) {
            Ok(text) => load(Some(text)),
            Err(_) => Loaded::Invalid(Settings::default(), "It isn't saved as UTF-8 text.".to_string()),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Repair values that parse but can't be used.
    fn sanitize(&mut self) {
        // Version 1 took the keys without noting how Windows was set, and always gave them back
        // the same way. Carry that on for a takeover it made.
        if self.schema_version < 2 && self.replace_snipping && self.keys_before.is_none() {
            self.keys_before = Some(KeysBefore::ASSUMED);
        }
        // Before version 3, one switch took both keys: whoever had it on keeps both.
        if std::mem::take(&mut self.replace_snipping) {
            self.take_win_shift_s = true;
            self.take_print_screen = true;
        }
        self.keys_before = self.keys_before.filter(|note| note.win_s_held || note.print_screen_held);
        self.schema_version = self.schema_version.max(SCHEMA_VERSION);
        if self.palette.is_empty() {
            self.palette = Rgba::DEFAULT_PALETTE.to_vec();
        }
        self.palette.truncate(12);
        if !(1.0..=40.0).contains(&self.style.width) {
            self.style.width = Style::default().width;
        }
        if self.style.color.a == 0 {
            self.style.color.a = 255;
        }
        self.hotkeys.upgrade();
        if self.start_width.is_some_and(|w| !(1.0..=40.0).contains(&w)) {
            self.start_width = None;
        }
        if let Some(c) = &mut self.start_color {
            c.a = 255;
        }
        if self.last_region.is_some_and(|[_, _, w, h]| w < 2 || h < 2) {
            self.last_region = None;
        }
        self.tool_keys.sanitize();
        if self.auto_tool == Some(Tool::Select) {
            self.auto_tool = None;
        }
        if self.file_name.trim().is_empty() {
            self.file_name = Settings::default().file_name;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_that_is_not_there_is_missing() {
        let dir = std::env::temp_dir().join(format!("prism-settings-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        assert!(matches!(Settings::read(&file, 1, Settings::load), Loaded::Missing(_)));
        std::fs::write(&file, r#"{"file_name": "mine"}"#).unwrap();
        assert!(matches!(Settings::read(&file, 1, Settings::load), Loaded::Ok(s) if s.file_name == "mine"));
        // As Windows PowerShell's `>` writes it.
        let utf16: Vec<u8> = [0xFEFF].into_iter().chain(r#"{"file_name": "mine"}"#.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        std::fs::write(&file, utf16).unwrap();
        assert!(matches!(Settings::read(&file, 1, Settings::load), Loaded::Invalid(..)));
        std::fs::write(&file, "").unwrap();
        assert!(matches!(Settings::read(&file, 1, Settings::load), Loaded::Invalid(..)));
        // A folder is there and can't be read as a file, which stands in for any other refusal.
        assert!(matches!(Settings::read(&dir, 2, Settings::load), Loaded::Unreadable(..)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_and_round_trip() {
        assert_eq!(Settings::load(None), Loaded::Missing(Settings::default()));
        let s = Settings {
            enter_action: EnterAction::Save,
            finish_key: FinishKey::Both,
            quick_finish: QuickFinish::Always,
            auto_tool: Some(Tool::Draw),
            popup_position: PopupPosition::TopCenter,
            toolbar_place: ToolbarPlace::Left,
            smoothing: Smoothing::Strong,
            ..Settings::default()
        };
        assert_eq!(Settings::load(Some(&s.to_json())), Loaded::Ok(s));
    }

    #[test]
    fn partial_file_takes_defaults() {
        let Loaded::Ok(s) = Settings::load(Some(r#"{"magnifier": false, "future_field": 3, "hotkeys": {"text": "Win+Shift+T"}}"#)) else {
            panic!()
        };
        assert!(!s.magnifier);
        assert_eq!(s.smoothing, Smoothing::Medium, "files from before smoothing get it too");
        assert_eq!(s.hotkeys.text, "Win+Shift+T");
        assert_eq!(s.hotkeys.region, "Ctrl+Alt+S");
    }

    #[test]
    fn old_files_with_the_pen_still_load() {
        let Loaded::Ok(s) = Settings::load(Some(r#"{"tool": "pen", "auto_tool": "pen", "tool_keys": {"pen": "q"}}"#)) else { panic!() };
        assert_eq!(s.tool, Tool::Draw);
        assert_eq!(s.auto_tool, Some(Tool::Draw));
        assert_eq!(s.tool_keys.key(Tool::Draw), 'Q');
    }

    #[test]
    fn old_print_screen_shortcuts_upgrade() {
        // Print Screen as the shortcut, and a second one: the second becomes the shortcut.
        let Loaded::Ok(s) = Settings::load(Some(r#"{"hotkeys": {"region": "PrintScreen", "region_alt": "Ctrl+Shift+X"}}"#)) else { panic!() };
        assert_eq!((s.hotkeys.region.as_str(), s.hotkeys.region_alt.as_str()), ("Ctrl+Shift+X", ""));
        assert!(!s.to_json().contains("region_alt"));
        // Print Screen with the second one off: no shortcut of its own.
        let Loaded::Ok(s) = Settings::load(Some(r#"{"hotkeys": {"region": "PrintScreen", "region_alt": ""}}"#)) else { panic!() };
        assert_eq!(s.hotkeys.region, "");
        // A shortcut of the user's own stays, and a stray second one is dropped.
        let Loaded::Ok(s) = Settings::load(Some(r#"{"hotkeys": {"region": "Win+Shift+A", "region_alt": "Ctrl+Alt+S"}}"#)) else { panic!() };
        assert_eq!(s.hotkeys.region, "Win+Shift+A");
        assert!(is_print_screen(" PrtSc ") && !is_print_screen("Shift+PrintScreen"));
    }

    #[test]
    fn captures_start_with_the_chosen_colour_and_size() {
        let last = Style { color: Rgba::BLUE, width: 9.0, fill: true };
        let mut s = Settings { style: last, ..Settings::default() };
        assert_eq!(s.starting_style(), last);
        s.start_color = Some(Rgba::RED);
        s.start_width = Some(3.0);
        assert_eq!(s.starting_style(), Style { color: Rgba::RED, width: 3.0, fill: true });
        let Loaded::Ok(s) = Settings::load(Some(r##"{"start_color": "#00FF0000", "start_width": 0}"##)) else { panic!() };
        assert_eq!((s.start_color.map(|c| c.a), s.start_width), (Some(255), None));
    }

    #[test]
    fn only_someone_new_gets_the_welcome() {
        assert!(!Settings::default().onboarded);
        let Loaded::Ok(s) = Settings::load(Some(r#"{"magnifier": false}"#)) else { panic!() };
        assert!(s.onboarded, "a file from before the welcome counts as seen");
        let Loaded::Ok(s) = Settings::load(Some(r#"{"onboarded": false}"#)) else { panic!() };
        assert!(!s.onboarded);
    }

    #[test]
    fn a_takeover_remembers_how_windows_was() {
        // Round trip, with the setting never set and with it set.
        for before in [KeysBefore { win_s_off: true, ..KeysBefore::ASSUMED }, KeysBefore { print_screen: Some(0), print_screen_held: true, ..KeysBefore::default() }] {
            let s = Settings { take_print_screen: true, keys_before: Some(before), ..Settings::default() };
            assert_eq!(Settings::load(Some(&s.to_json())), Loaded::Ok(s));
        }
        // Nothing held: nothing written.
        assert!(!Settings::default().to_json().contains("keys_before"));
        // A version 1 file that had taken the keys gives them back as version 1 did.
        let Loaded::Ok(s) = Settings::load(Some(r#"{"schema_version": 1, "replace_snipping": true}"#)) else { panic!() };
        assert_eq!((s.keys_before, s.schema_version), (Some(KeysBefore::ASSUMED), SCHEMA_VERSION));
        // One that hadn't has nothing to give back.
        let Loaded::Ok(s) = Settings::load(Some(r#"{"schema_version": 1, "replace_snipping": false}"#)) else { panic!() };
        assert_eq!((s.keys_before, s.schema_version), (None, SCHEMA_VERSION));
        // A current file with the switch on and nothing noted hasn't taken them yet.
        let Loaded::Ok(s) = Settings::load(Some(r#"{"schema_version": 2, "replace_snipping": true}"#)) else { panic!() };
        assert_eq!(s.keys_before, None);
    }

    #[test]
    fn the_old_single_switch_becomes_both_keys() {
        // On: both keys, still held, with the note of how Windows was set as it stood.
        let old = r#"{"schema_version": 2, "replace_snipping": true, "keys_before": {"print_screen": null, "win_s_off": true}}"#;
        let Loaded::Ok(mut s) = Settings::load(Some(old)) else { panic!() };
        assert!(s.take_win_shift_s && s.take_print_screen);
        assert_eq!(s.keys_before, Some(KeysBefore { print_screen: None, win_s_off: true, print_screen_held: true, win_s_held: true }));
        // The old switch isn't written again, and what's written reads back the same.
        assert!(!s.to_json().contains("replace_snipping"));
        assert_eq!(Settings::load(Some(&s.to_json())), Loaded::Ok(s.clone()));
        // Turning one off afterwards sticks.
        s.set_takes(WindowsKey::PrintScreen, false);
        let Loaded::Ok(s) = Settings::load(Some(&s.to_json())) else { panic!() };
        assert!(s.take_win_shift_s && !s.take_print_screen);
        // Version 1 is the same, with the note it never made filled in.
        let Loaded::Ok(s) = Settings::load(Some(r#"{"schema_version": 1, "replace_snipping": true}"#)) else { panic!() };
        assert!(s.take_win_shift_s && s.take_print_screen);
        // Off, or not there: neither.
        for off in [r#"{"schema_version": 2, "replace_snipping": false}"#, "{}"] {
            let Loaded::Ok(s) = Settings::load(Some(off)) else { panic!() };
            assert!(!s.take_win_shift_s && !s.take_print_screen);
        }
        // Off, with a hand-back still owed: owed for both.
        let owed = r#"{"schema_version": 2, "replace_snipping": false, "keys_before": {"print_screen": 1, "win_s_off": false}}"#;
        let Loaded::Ok(s) = Settings::load(Some(owed)) else { panic!() };
        assert_eq!(s.keys_before, Some(KeysBefore::ASSUMED));
    }

    #[test]
    fn a_note_lets_go_of_one_key_at_a_time() {
        let both = KeysBefore { print_screen: Some(0), win_s_off: true, print_screen_held: true, win_s_held: true };
        let win = both.without(WindowsKey::PrintScreen).expect("Win+Shift+S is still held");
        assert!(win.holds(WindowsKey::WinShiftS) && !win.holds(WindowsKey::PrintScreen) && win.win_s_off);
        assert_eq!(win.without(WindowsKey::WinShiftS), None);
        let print = both.without(WindowsKey::WinShiftS).expect("Print Screen is still held");
        assert_eq!(print, KeysBefore { print_screen: Some(0), print_screen_held: true, ..KeysBefore::default() });
    }

    #[test]
    fn invalid_keeps_defaults_and_reports() {
        assert!(matches!(Settings::load(Some("{ nope")), Loaded::Invalid(_, _)));
    }

    #[test]
    fn sanitize_repairs() {
        let Loaded::Ok(s) = Settings::load(Some(r##"{"palette": [], "style": {"color": "#00000000", "width": 0, "fill": false}, "file_name": " "}"##))
        else {
            panic!()
        };
        assert_eq!(s.palette.len(), 8);
        assert_eq!(s.style.width, 4.0);
        assert_eq!(s.style.color.a, 255);
        assert_eq!(s.file_name, Settings::default().file_name);
    }
}
