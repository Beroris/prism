//! Global shortcuts: parse "Cmd+Shift+2" and register it with Carbon's `RegisterEventHotKey`.
//!
//! That call is old, but it is still the one way to get a system-wide shortcut that needs no
//! permission: an event tap would need Accessibility or Input Monitoring. A press arrives as an
//! event on the main run loop, so nothing runs or polls while idle.
//!
//! Shortcuts are written in the settings file the way the Windows ones are, with Mac names for
//! the modifiers: `Ctrl`, `Alt` (Option), `Shift` and `Cmd`. Keys are named by where they sit on
//! a US keyboard, which is how macOS itself identifies them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

/// What `prism-core` gives a new settings file is Windows' (Print Screen and so on). These are
/// the Mac ones. Region and screen sit beside the system's own ⇧⌘3 and ⇧⌘4, which they leave
/// alone; the rest are the Windows shortcuts with Control and Option.
pub const DEFAULTS: [&str; 5] = ["Cmd+Shift+2", "Cmd+Shift+1", "Ctrl+Alt+T", "Ctrl+Alt+O", "Ctrl+Alt+Shift+O"];

const CMD: u32 = 0x0100;
const SHIFT: u32 = 0x0200;
const OPTION: u32 = 0x0800;
const CONTROL: u32 = 0x1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    /// Carbon modifier bits.
    pub mods: u32,
    /// The virtual key code: a place on the keyboard, not a character.
    pub code: u16,
}

/// Every key a shortcut can end in: its code, its name in the settings file, and how it's shown.
const KEYS: [(u16, &str, &str); 67] = [
    (0, "A", "A"), (11, "B", "B"), (8, "C", "C"), (2, "D", "D"), (14, "E", "E"), (3, "F", "F"), (5, "G", "G"), (4, "H", "H"), (34, "I", "I"),
    (38, "J", "J"), (40, "K", "K"), (37, "L", "L"), (46, "M", "M"), (45, "N", "N"), (31, "O", "O"), (35, "P", "P"), (12, "Q", "Q"),
    (15, "R", "R"), (1, "S", "S"), (17, "T", "T"), (32, "U", "U"), (9, "V", "V"), (13, "W", "W"), (7, "X", "X"), (16, "Y", "Y"), (6, "Z", "Z"),
    (29, "0", "0"), (18, "1", "1"), (19, "2", "2"), (20, "3", "3"), (21, "4", "4"), (23, "5", "5"), (22, "6", "6"), (26, "7", "7"),
    (28, "8", "8"), (25, "9", "9"),
    (122, "F1", "F1"), (120, "F2", "F2"), (99, "F3", "F3"), (118, "F4", "F4"), (96, "F5", "F5"), (97, "F6", "F6"), (98, "F7", "F7"),
    (100, "F8", "F8"), (101, "F9", "F9"), (109, "F10", "F10"), (103, "F11", "F11"), (111, "F12", "F12"), (105, "F13", "F13"),
    (107, "F14", "F14"), (113, "F15", "F15"), (106, "F16", "F16"), (64, "F17", "F17"), (79, "F18", "F18"), (80, "F19", "F19"),
    (90, "F20", "F20"),
    (49, "Space", "Space"), (48, "Tab", "\u{21E5}"), (117, "Delete", "\u{2326}"), (115, "Home", "\u{2196}"), (119, "End", "\u{2198}"),
    (116, "PageUp", "\u{21DE}"), (121, "PageDown", "\u{21DF}"), (123, "Left", "\u{2190}"), (124, "Right", "\u{2192}"),
    (126, "Up", "\u{2191}"), (125, "Down", "\u{2193}"),
];

fn key_code(name: &str) -> Option<u16> {
    let name = name.trim();
    KEYS.iter().find(|(_, known, _)| known.eq_ignore_ascii_case(name)).map(|(code, _, _)| *code)
}

/// The name the settings file uses for a key code, for the keys `parse` understands.
pub fn name_from_code(code: u16) -> Option<&'static str> {
    KEYS.iter().find(|(known, _, _)| *known == code).map(|(_, name, _)| *name)
}

/// Parse "Cmd+Shift+S". Empty text means "no shortcut" and returns `Ok(None)`.
pub fn parse(text: &str) -> Result<Option<Chord>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let mut mods = 0;
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let (key, modifiers) = parts.split_last().ok_or("empty shortcut")?;
    for m in modifiers {
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => CONTROL,
            "shift" => SHIFT,
            "alt" | "option" | "opt" => OPTION,
            // A settings file brought over from Windows says Win for the same key.
            "cmd" | "command" | "win" | "super" | "meta" => CMD,
            other => return Err(format!("unknown modifier \"{other}\" in \"{text}\"")),
        };
    }
    let code = key_code(key).ok_or_else(|| format!("unknown key \"{key}\" in \"{text}\""))?;
    Ok(Some(Chord { mods, code }))
}

/// Modifier keys held with a recorded key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
}

/// Keys that can be a shortcut on their own, or with only Shift or Option: none of them types
/// anything, and no app expects them.
fn stands_alone(key: &str) -> bool {
    key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| (13..=20).contains(&n))
}

/// The settings text for keys pressed in the shortcut recorder, as "Ctrl+Alt+Shift+Cmd+Key", or
/// why they can't be a shortcut.
pub fn recorded(held: Held, code: u16) -> Result<String, String> {
    let key = name_from_code(code).ok_or("That key can't be a shortcut. Try a letter, a number or a function key.")?;
    // Option with a letter types a character (⌥S is ß), so it doesn't count on its own.
    if !(held.cmd || held.ctrl || stands_alone(key)) {
        return Err("Add \u{2318} or \u{2303}, so that typing still works.".to_string());
    }
    let mut parts = Vec::new();
    for (on, name) in [(held.ctrl, "Ctrl"), (held.alt, "Alt"), (held.shift, "Shift"), (held.cmd, "Cmd")] {
        if on {
            parts.push(name);
        }
    }
    parts.push(key);
    Ok(parts.join("+"))
}

/// Whether these are the keys that close a window, Command-Q and Command-W, by what the key types
/// as the menus go by. They're never recorded: held system-wide, they'd stop working everywhere.
pub fn closes_window(held: Held, typed: &str) -> bool {
    held == Held { cmd: true, ..Held::default() } && ["q", "w"].iter().any(|key| typed.eq_ignore_ascii_case(key))
}

/// Whether two shortcut texts mean the same keys, however they're written.
pub fn same(a: &str, b: &str) -> bool {
    match (parse(a), parse(b)) {
        (Ok(Some(x)), Ok(Some(y))) => x == y,
        (Ok(None), Ok(None)) => true,
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}

/// A shortcut the way a Mac shows it: "⌃⌥⇧⌘S". Text that isn't a shortcut is
/// shown as it was written, and no shortcut as nothing.
pub fn pretty(text: &str) -> String {
    match parse(text) {
        Ok(Some(chord)) => {
            let mut out = String::new();
            for (bit, glyph) in [(CONTROL, '\u{2303}'), (OPTION, '\u{2325}'), (SHIFT, '\u{21E7}'), (CMD, '\u{2318}')] {
                if chord.mods & bit != 0 {
                    out.push(glyph);
                }
            }
            out.push_str(KEYS.iter().find(|(code, _, _)| *code == chord.code).map(|(_, _, shown)| *shown).unwrap_or("?"));
            out
        }
        Ok(None) => String::new(),
        Err(_) => text.trim().to_string(),
    }
}

/// A shortcut said aloud, for VoiceOver: "Control Option S".
pub fn spoken(text: &str) -> String {
    match parse(text) {
        Ok(Some(chord)) => {
            let mut parts = Vec::new();
            for (bit, name) in [(CONTROL, "Control"), (OPTION, "Option"), (SHIFT, "Shift"), (CMD, "Command")] {
                if chord.mods & bit != 0 {
                    parts.push(name);
                }
            }
            parts.push(name_from_code(chord.code).unwrap_or("?"));
            parts.join(" ")
        }
        _ => "none".to_string(),
    }
}

/// The key to show beside a menu item, and its modifiers, as AppKit wants them: the character
/// in lower case and `NSEventModifierFlags` bits. `None` for no shortcut, or a key a menu
/// can't show.
pub fn menu_equivalent(text: &str) -> Option<(String, usize)> {
    let chord = parse(text).ok().flatten()?;
    let name = name_from_code(chord.code)?;
    let key = match name {
        "Space" => " ".to_string(),
        "Tab" => "\t".to_string(),
        "Delete" => "\u{F728}".to_string(),
        "Home" => "\u{F729}".to_string(),
        "End" => "\u{F72B}".to_string(),
        "PageUp" => "\u{F72C}".to_string(),
        "PageDown" => "\u{F72D}".to_string(),
        "Up" => "\u{F700}".to_string(),
        "Down" => "\u{F701}".to_string(),
        "Left" => "\u{F702}".to_string(),
        "Right" => "\u{F703}".to_string(),
        f if f.len() > 1 && f.starts_with('F') => {
            let n: u32 = f[1..].parse().ok()?;
            char::from_u32(0xF704 + n - 1)?.to_string()
        }
        other => other.to_ascii_lowercase(),
    };
    let mut flags = 0usize;
    for (bit, flag) in [(SHIFT, 1usize << 17), (CONTROL, 1 << 18), (OPTION, 1 << 19), (CMD, 1 << 20)] {
        if chord.mods & bit != 0 {
            flags |= flag;
        }
    }
    Some((key, flags))
}

// --- Carbon -----------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

type Handler = unsafe extern "C" fn(call: *mut c_void, event: *mut c_void, user: *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetEventDispatcherTarget() -> *mut c_void;
    fn InstallEventHandler(target: *mut c_void, handler: Handler, count: usize, types: *const EventTypeSpec, user: *mut c_void, out: *mut *mut c_void) -> i32;
    fn RegisterEventHotKey(code: u32, mods: u32, id: HotKeyId, target: *mut c_void, options: u32, out: *mut *mut c_void) -> i32;
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
    fn GetEventParameter(event: *mut c_void, name: u32, kind: u32, actual: *mut u32, size: usize, actual_size: *mut usize, out: *mut c_void) -> i32;
    fn CopySymbolicHotKeys(out: *mut *const c_void) -> i32;
}

const fn four(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

const SIGNATURE: u32 = four(b"Prsm");
const EVENT_CLASS_KEYBOARD: u32 = four(b"keyb");
const EVENT_HOTKEY_PRESSED: u32 = 5;
const PARAM_DIRECT_OBJECT: u32 = four(b"----");
const TYPE_HOTKEY_ID: u32 = four(b"hkid");

thread_local! {
    /// The shortcuts held now, by the id they were registered under.
    static HELD: RefCell<HashMap<u32, usize>> = RefCell::new(HashMap::new());
    static ON_PRESS: std::cell::Cell<Option<fn(u32)>> = const { std::cell::Cell::new(None) };
}

unsafe extern "C" fn pressed(_call: *mut c_void, event: *mut c_void, _user: *mut c_void) -> i32 {
    let mut id = HotKeyId { signature: 0, id: 0 };
    let got = unsafe {
        GetEventParameter(event, PARAM_DIRECT_OBJECT, TYPE_HOTKEY_ID, std::ptr::null_mut(), std::mem::size_of::<HotKeyId>(), std::ptr::null_mut(), (&raw mut id).cast())
    };
    if got == 0 && id.signature == SIGNATURE {
        // A panic can't cross back into Carbon. It's written down, and said when the run loop
        // comes round.
        crate::mac::crash::guard(|| {
            if let Some(handler) = ON_PRESS.get() {
                handler(id.id);
            }
        });
    }
    0
}

/// Send presses of registered shortcuts to `handler`, on the main thread. Call once.
pub fn install(handler: fn(u32)) {
    ON_PRESS.set(Some(handler));
    let types = [EventTypeSpec { class: EVENT_CLASS_KEYBOARD, kind: EVENT_HOTKEY_PRESSED }];
    unsafe {
        InstallEventHandler(GetEventDispatcherTarget(), pressed, 1, types.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut());
    }
}

/// Register the shortcut written as `text` under `id`, in place of whatever `id` had. Empty
/// text registers nothing. Returns a message for the user on failure.
pub fn register(id: u32, text: &str) -> Result<(), String> {
    unregister(id);
    let Some(chord) = parse(text)? else { return Ok(()) };
    let mut held = std::ptr::null_mut();
    let status = unsafe { RegisterEventHotKey(chord.code as u32, chord.mods, HotKeyId { signature: SIGNATURE, id }, GetEventDispatcherTarget(), 0, &mut held) };
    if status != 0 || held.is_null() {
        return Err(format!("{} is already used by another app", pretty(text)));
    }
    HELD.with(|h| h.borrow_mut().insert(id, held as usize));
    // Registering works even for a shortcut macOS keeps for itself, and then macOS wins.
    if system_uses(chord) {
        return Err(format!("{} is one of macOS\u{2019}s own shortcuts, which comes first. Choose another, or turn that one off in System Settings.", pretty(text)));
    }
    Ok(())
}

pub fn unregister(id: u32) {
    if let Some(held) = HELD.with(|h| h.borrow_mut().remove(&id)) {
        unsafe {
            UnregisterEventHotKey(held as *mut c_void);
        }
    }
}

/// Whether `chord` is one of the shortcuts macOS has switched on for itself, such as ⇧⌘4.
pub fn system_uses(chord: Chord) -> bool {
    use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
    let mut list: *const c_void = std::ptr::null();
    if unsafe { CopySymbolicHotKeys(&mut list) } != 0 || list.is_null() {
        return false;
    }
    // A CFArray of CFDictionaries, which are NSArray and NSDictionary under another name. It
    // was made for this call, so it's this code's to release.
    let Some(list) = (unsafe { objc2::rc::Retained::from_raw(list as *mut NSArray<NSDictionary<NSString, NSNumber>>) }) else { return false };
    let number = |entry: &NSDictionary<NSString, NSNumber>, key: &str| entry.objectForKey(&NSString::from_str(key)).map(|n| n.as_i64());
    list.iter().any(|entry| {
        number(&entry, "kHISymbolicHotKeyEnabled").is_some_and(|on| on != 0)
            && number(&entry, "kHISymbolicHotKeyCode") == Some(chord.code as i64)
            // Carbon's modifier bits again, in a wider number.
            && number(&entry, "kHISymbolicHotKeyModifiers").is_some_and(|mods| mods as u32 & (CMD | SHIFT | OPTION | CONTROL) == chord.mods)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_q_and_command_w_are_left_for_the_window() {
        let cmd = Held { cmd: true, ..Held::default() };
        assert!(closes_window(cmd, "q") && closes_window(cmd, "w") && closes_window(cmd, "Q"));
        assert!(!closes_window(cmd, "s") && !closes_window(cmd, "") && !closes_window(Held::default(), "q"));
        assert!(!closes_window(Held { shift: true, ..cmd }, "q"), "with another key held, it can be a shortcut");
    }

    #[test]
    fn parses_common_shortcuts() {
        assert_eq!(parse("Cmd+Shift+2").unwrap(), Some(Chord { mods: CMD | SHIFT, code: 19 }));
        assert_eq!(parse("ctrl + option + s").unwrap(), Some(Chord { mods: CONTROL | OPTION, code: 1 }));
        assert_eq!(parse("F13").unwrap(), Some(Chord { mods: 0, code: 105 }));
        assert_eq!(parse("Win+Shift+A").unwrap(), parse("Cmd+Shift+A").unwrap(), "a Windows file's Win key is Command");
        assert_eq!(parse("").unwrap(), None);
        assert!(parse("Hyper+S").is_err());
        assert!(parse("Ctrl+Foo").is_err());
        assert!(parse("Shift+PrintScreen").is_err(), "a Mac keyboard has no Print Screen");
    }

    #[test]
    fn the_defaults_are_shortcuts_and_all_different() {
        let chords: Vec<Chord> = DEFAULTS.iter().map(|text| parse(text).unwrap().unwrap()).collect();
        for (i, a) in chords.iter().enumerate() {
            assert!(chords[i + 1..].iter().all(|b| a != b));
        }
        // None is one macOS ships switched on: ⇧⌘3, 4, 5 and 6, with or without Control.
        for chord in &chords {
            let system = chord.mods & CMD != 0 && chord.mods & SHIFT != 0 && [20, 21, 23, 22].contains(&chord.code);
            assert!(!system);
        }
    }

    #[test]
    fn recorded_keys_read_back_as_the_same_shortcut() {
        let ctrl_alt = Held { ctrl: true, alt: true, ..Held::default() };
        assert_eq!(recorded(ctrl_alt, 1).unwrap(), "Ctrl+Alt+S");
        let all = Held { ctrl: true, alt: true, shift: true, cmd: true };
        assert_eq!(recorded(all, 49).unwrap(), "Ctrl+Alt+Shift+Cmd+Space");
        for (code, _, _) in KEYS {
            let text = recorded(ctrl_alt, code).unwrap();
            assert_eq!(parse(&text).unwrap().map(|c| c.code), Some(code), "{text}");
        }
    }

    #[test]
    fn a_recorded_shortcut_must_leave_typing_alone() {
        let none = Held::default();
        let shift = Held { shift: true, ..Held::default() };
        let option = Held { alt: true, ..Held::default() };
        assert_eq!(recorded(none, 105).unwrap(), "F13");
        assert_eq!(recorded(shift, 105).unwrap(), "Shift+F13");
        assert!(recorded(none, 1).is_err());
        assert!(recorded(shift, 1).is_err(), "Shift+S types a capital S");
        assert!(recorded(option, 1).is_err(), "Option+S types a character too");
        assert!(recorded(none, 122).is_err(), "F1 is brightness, or help");
        assert!(recorded(Held { cmd: true, ..Held::default() }, 53).is_err(), "keys parse can't read back");
    }

    #[test]
    fn shortcuts_compare_by_their_keys() {
        assert!(same("Ctrl+Alt+S", "option + control + s"));
        assert!(same("", " "));
        assert!(!same("Cmd+S", "Cmd+Shift+S"));
    }

    #[test]
    fn shortcuts_are_shown_the_way_a_mac_shows_them() {
        assert_eq!(pretty("Cmd+Shift+2"), "\u{21E7}\u{2318}2");
        assert_eq!(pretty("Ctrl+Alt+Shift+O"), "\u{2303}\u{2325}\u{21E7}O");
        assert_eq!(pretty("Cmd+Left"), "\u{2318}\u{2190}");
        assert_eq!(pretty(""), "");
        assert_eq!(pretty("Shift+PrintScreen"), "Shift+PrintScreen", "what can't be read is shown as written");
        assert_eq!(spoken("Ctrl+Alt+T"), "Control Option T");
        assert_eq!(menu_equivalent("Cmd+Shift+2"), Some(("2".to_string(), (1 << 17) | (1 << 20))));
        assert_eq!(menu_equivalent("Ctrl+F5").map(|(key, _)| key), Some("\u{F708}".to_string()));
        assert_eq!(menu_equivalent(""), None);
    }
}
