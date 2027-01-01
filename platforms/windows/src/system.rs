//! Registry-backed bits of system integration: start with Windows, the Windows 11 setting
//! that gives the Print Screen key to Snipping Tool, and Explorer's Win+S shortcuts. Plus the
//! standard dialogs.

use crate::util::{APP_NAME, wide, wide_path};
use prism_core::settings::{KeysBefore, WindowsKey};
use std::path::{Path, PathBuf};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HWND, WIN32_ERROR};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog,
    IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONQUESTION, MB_YESNO, IDYES, MessageBoxW};
use windows::core::PCWSTR;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const KEYBOARD_KEY: &str = "Control Panel\\Keyboard";
const SNIP_VALUE: &str = "PrintScreenKeyForSnippingEnabled";

fn open_key(path: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let p = wide(path);
    let mut key = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), Some(0), access, &mut key).ok().ok()? };
    Some(key)
}

/// What a registry value holds, when Windows will say: `Ok(None)` if it was never set, or the
/// key it would be under isn't there at all. `Err` if there's no telling: Windows wouldn't
/// let it be read, or there was more of it than fits here. That isn't the same as never set,
/// and where the difference decides what gets written, this is what to ask.
fn value_at(path: &str, name: &str) -> Result<Option<(REG_VALUE_TYPE, Vec<u8>)>, ()> {
    let (p, n) = (wide(path), wide(name));
    let mut key = HKEY::default();
    let opened = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), Some(0), KEY_READ, &mut key) };
    if !answered(opened)? {
        return Ok(None);
    }
    let mut ty = REG_VALUE_TYPE::default();
    let mut buf = vec![0u8; 2048];
    let mut len = buf.len() as u32;
    let read = unsafe { RegQueryValueExW(key, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len)) };
    unsafe {
        let _ = RegCloseKey(key);
    }
    if !answered(read)? {
        return Ok(None);
    }
    buf.truncate(len as usize);
    Ok(Some((ty, buf)))
}

/// What Windows' answer about a key or a value comes to: it's there, it isn't, or (`Err`)
/// there's no telling.
fn answered(status: WIN32_ERROR) -> Result<bool, ()> {
    if status == ERROR_SUCCESS {
        Ok(true)
    } else if status == ERROR_FILE_NOT_FOUND {
        Ok(false)
    } else {
        Err(())
    }
}

/// [`value_at`], for where not knowing and never set come to the same.
fn read_value(path: &str, name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
    value_at(path, name).ok().flatten()
}

fn exe_command() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    format!("\"{}\" --background", exe.display())
}

pub fn autostart_enabled() -> bool {
    match read_value(RUN_KEY, APP_NAME) {
        Some((_, bytes)) => {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
            // Only "on" if it points at this exe; a stale entry from a moved exe counts as off.
            String::from_utf16_lossy(&units).eq_ignore_ascii_case(&exe_command())
        }
        None => false,
    }
}

pub fn set_autostart(on: bool) {
    let Some(key) = open_key(RUN_KEY, KEY_SET_VALUE) else { return };
    let name = wide(APP_NAME);
    unsafe {
        if on {
            let cmd = wide(&exe_command());
            let bytes = std::slice::from_raw_parts(cmd.as_ptr() as *const u8, cmd.len() * 2);
            let _ = RegSetValueExW(key, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes));
        } else {
            let _ = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
        }
        let _ = RegCloseKey(key);
    }
}

/// Windows' "Use the Print screen key to open Snipping Tool" setting as it stands: its value,
/// or `None` if it has never been set. `Err` if Windows won't say (see [`value_at`]).
fn printscreen_setting_read() -> Result<Option<u32>, ()> {
    Ok(match value_at(KEYBOARD_KEY, SNIP_VALUE)? {
        Some((ty, b)) if ty == REG_DWORD && b.len() >= 4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        _ => None,
    })
}

/// [`printscreen_setting_read`], for where not knowing and never set come to the same.
fn printscreen_setting() -> Option<u32> {
    printscreen_setting_read().ok().flatten()
}

/// Whether Windows sends Print Screen to Snipping Tool. Never set means on from Windows 11:
/// that has been its default since 2023.
pub fn snipping_owns_printscreen() -> bool {
    match printscreen_setting() {
        Some(value) => value != 0,
        None => windows_build() >= 22000,
    }
}

/// Set the Print Screen setting to `value`, or take it away again (`None`).
fn set_printscreen_setting(value: Option<u32>) -> bool {
    // Taking away what isn't there is done already, even where the key it would be under
    // can't be opened to write to, or has gone. Asked of the value itself, whatever kind it
    // is: one that isn't a number is still there to be taken away.
    if value.is_none() && matches!(value_at(KEYBOARD_KEY, SNIP_VALUE), Ok(None)) {
        return true;
    }
    let Some(key) = open_key(KEYBOARD_KEY, KEY_SET_VALUE) else { return false };
    let name = wide(SNIP_VALUE);
    let ok = unsafe {
        match value {
            Some(value) => RegSetValueExW(key, PCWSTR(name.as_ptr()), Some(0), REG_DWORD, Some(&value.to_le_bytes())).is_ok(),
            // Already gone is as good as taken away, and Windows says when that's so.
            None => answered(RegDeleteValueW(key, PCWSTR(name.as_ptr()))).is_ok(),
        }
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    ok
}

/// `note` with how Windows has `key` set right now added to it: what to write down before taking
/// it. `None` if Windows won't say how it's set: a note made anyway would say it had never been
/// set, and what's really there would be written over.
pub fn note_key(key: WindowsKey, mut note: KeysBefore) -> Option<KeysBefore> {
    match key {
        WindowsKey::PrintScreen => {
            note.print_screen = printscreen_setting_read().ok()?;
            note.print_screen_held = true;
        }
        WindowsKey::WinShiftS => {
            note.win_s_off = has_s(&disabled_hotkeys_read().ok()?);
            note.win_s_held = true;
        }
    }
    Some(note)
}

fn has_s(letters: &str) -> bool {
    letters.chars().any(|c| c.eq_ignore_ascii_case(&'S'))
}

/// Whether Explorer is set to leave the Win+S shortcuts alone, so Win+Shift+S does nothing.
pub fn win_s_keys_off() -> bool {
    disabled_hotkeys_read().is_ok_and(|letters| has_s(&letters))
}

/// Take `key` from Windows for Prism: Print Screen, or the Win+S keys, Win+Shift+S among them.
/// This changes Windows' settings and keeps no record of how they were: the caller has noted
/// that already (see [`note_key`]), somewhere it will still be found if Prism stops straight
/// after. Returns false if Windows' setting couldn't be changed.
pub fn take_key(key: WindowsKey) -> bool {
    match key {
        WindowsKey::PrintScreen => set_printscreen_setting(Some(0)),
        WindowsKey::WinShiftS => set_explorer_s_keys_off(true),
    }
}

/// Put Windows' setting for `key` back as `before` has it, and take it off the note. If the
/// note doesn't hold it, Prism never took it and nothing is touched. Returns false if the
/// setting couldn't be put back, in which case the note is kept for another try.
pub fn give_back_key(key: WindowsKey, before: &mut Option<KeysBefore>) -> bool {
    let Some(was) = before.filter(|note| note.holds(key)) else { return true };
    let back = match key {
        WindowsKey::PrintScreen => set_printscreen_setting(was.print_screen),
        WindowsKey::WinShiftS => set_explorer_s_keys_off(was.win_s_off),
    };
    if back {
        *before = was.without(key);
    }
    back
}

/// The letters whose Win shortcuts Explorer leaves alone, as a string such as "SV".
const ADVANCED_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
const DISABLED_HOTKEYS: &str = "DisabledHotkeys";

/// `letters` with `letter` added (`on`) or taken out, leaving the others as they were.
fn with_letter(letters: &str, letter: char, on: bool) -> String {
    let mut kept: String = letters.chars().filter(|c| !c.eq_ignore_ascii_case(&letter)).collect();
    if on {
        kept.push(letter);
    }
    kept
}

/// Make Explorer leave the Win+S shortcuts alone (`true`), Win+Shift+S included, so nothing
/// opens Snipping Tool and Prism can register the key, even over admin windows. Or let Explorer
/// have them again (`false`). Explorer reads this when it starts, so it takes effect at the next
/// sign-in or Explorer restart.
fn set_explorer_s_keys_off(off: bool) -> bool {
    // The other letters are written back along with this one, so they have to be known.
    let Ok(now) = disabled_hotkeys_read() else { return false };
    let next = with_letter(&now, 'S', off);
    if next == now {
        return true;
    }
    let Some(key) = open_key(ADVANCED_KEY, KEY_SET_VALUE) else { return false };
    let name = wide(DISABLED_HOTKEYS);
    let ok = unsafe {
        if next.is_empty() {
            RegDeleteValueW(key, PCWSTR(name.as_ptr())).is_ok()
        } else {
            let text = wide(&next);
            let bytes = std::slice::from_raw_parts(text.as_ptr() as *const u8, text.len() * 2);
            RegSetValueExW(key, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes)).is_ok()
        }
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    ok
}

/// The letters in Explorer's `DisabledHotkeys`, or none if it isn't set. `Err` if Windows won't
/// say (see [`value_at`]).
fn disabled_hotkeys_read() -> Result<String, ()> {
    Ok(value_at(ADVANCED_KEY, DISABLED_HOTKEYS)?.and_then(text_of).unwrap_or_default())
}

#[link(name = "ntdll")]
unsafe extern "system" {
    /// The version Windows really is, whatever this exe's manifest says it knows of.
    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

/// Windows' build number, such as 19045 for Windows 10 22H2 or 26100 for Windows 11 24H2. 0 if
/// Windows won't say.
pub fn windows_build() -> u32 {
    static BUILD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut info = OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        if unsafe { RtlGetVersion(&mut info) } == 0 { info.dwBuildNumber } else { 0 }
    })
}

/// Windows and its version alone, such as "Windows 11 (build 26200)", for the form that reports
/// a problem.
pub fn windows_name() -> String {
    prism_core::report::windows_name(Some(windows_build()).filter(|build| *build != 0))
}

pub fn ask(hwnd: HWND, text: &str) -> bool {
    let t = wide(text);
    let c = wide(APP_NAME);
    unsafe { MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), MB_YESNO | MB_ICONQUESTION) == IDYES }
}

fn item_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

fn folder_item(dir: &Path) -> Option<IShellItem> {
    let w = wide_path(dir);
    unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).ok() }
}

/// "Save as" for a PNG. Returns the chosen path.
/// Ask where to save a PNG. With no `owner` the dialog stands on its own, as it has to once
/// the capture that would have owned it has closed.
pub fn save_dialog(owner: Option<HWND>, dir: &Path, name: &str) -> Option<PathBuf> {
    unsafe {
        let d: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filter_name = wide("PNG image");
        let filter_spec = wide("*.png");
        let filters = [COMDLG_FILTERSPEC { pszName: PCWSTR(filter_name.as_ptr()), pszSpec: PCWSTR(filter_spec.as_ptr()) }];
        let _ = d.SetFileTypes(&filters);
        let ext = wide("png");
        let _ = d.SetDefaultExtension(PCWSTR(ext.as_ptr()));
        let n = wide(name);
        let _ = d.SetFileName(PCWSTR(n.as_ptr()));
        if let Some(folder) = folder_item(dir) {
            let _ = d.SetFolder(&folder);
        }
        let opts = d.GetOptions().unwrap_or_default();
        let _ = d.SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM);
        d.Show(owner).ok()?;
        item_path(&d.GetResult().ok()?)
    }
}

pub fn pick_folder(owner: HWND, start: &Path) -> Option<PathBuf> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = d.GetOptions().unwrap_or_default();
        let _ = d.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);
        if let Some(folder) = folder_item(start) {
            let _ = d.SetFolder(&folder);
        }
        let title = wide("Choose where screenshots are saved");
        let _ = d.SetTitle(PCWSTR(title.as_ptr()));
        d.Show(Some(owner)).ok()?;
        item_path(&d.GetResult().ok()?)
    }
}

/// A text value under `HKEY_CURRENT_USER\path`.
pub fn read_string(path: &str, name: &str) -> Option<String> {
    text_of(read_value(path, name)?)
}

/// A registry value as text, if text is what it holds.
fn text_of((ty, bytes): (REG_VALUE_TYPE, Vec<u8>)) -> Option<String> {
    if ty != REG_SZ && ty != windows::Win32::System::Registry::REG_EXPAND_SZ {
        return None;
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    Some(String::from_utf16_lossy(&units))
}

/// The accent colour set in Windows, in the shade Windows itself uses on a dark or light
/// background: a lighter step on dark, a deeper one on light, so it reads either way.
pub fn windows_accent(dark: bool) -> Option<prism_core::Rgba> {
    // Seven shades, lightest first, four bytes each (R, G, B, unused); the fourth is the colour
    // as chosen.
    if let Some((_, palette)) = read_value(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent","AccentPalette") {
        let shade = |i: usize| palette.get(i * 4..i * 4 + 3).map(|c| prism_core::Rgba::rgb(c[0], c[1], c[2]));
        if dark {
            if let Some(c) = shade(1) {
                return Some(c);
            }
        } else if let Some(deepest) = shade(6) {
            // On white, the first shade deep enough for small text (4.5:1): the accent colours
            // notes and hints as well as fills, and a pale accent's first dark step is faint.
            return Some([4, 5].into_iter().filter_map(shade).find(|c| contrast_on_white(*c) >= 4.5).unwrap_or(deepest));
        }
    }
    // Older builds: just the colour, as 0xAABBGGRR.
    let (_, v) = read_value(r"Software\Microsoft\Windows\DWM","AccentColor")?;
    let v = u32::from_le_bytes(v.get(..4)?.try_into().ok()?);
    Some(prism_core::Rgba::rgb(v as u8, (v >> 8) as u8, (v >> 16) as u8))
}

/// Prism's accent for a dark or light background, as the setting asks.
pub fn accent(choice: prism_core::settings::Accent, dark: bool) -> prism_core::Rgba {
    use prism_core::settings::Accent;
    let violet = if dark { prism_core::Rgba::rgb(0x8B, 0x5C, 0xF6) } else { prism_core::Rgba::rgb(0x7C, 0x3A, 0xED) };
    match choice {
        Accent::Violet => readable(violet, dark),
        Accent::Windows => readable(windows_accent(dark).unwrap_or(violet), dark),
    }
}

/// `c`, lightened on dark or deepened on light until small text in it reads on Prism's
/// background (4.5:1). The accent colours notes and hints as well as fills.
fn readable(c: prism_core::Rgba, dark: bool) -> prism_core::Rgba {
    let (bg, toward) = if dark { (prism_core::Rgba::rgb(0x1C, 0x1C, 0x1C), 255.0) } else { (prism_core::Rgba::rgb(0xFF, 0xFF, 0xFF), 0.0) };
    let contrast = |a: prism_core::Rgba| {
        let (x, y) = (luminance(a), luminance(bg));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    };
    let step = |v: u8, k: f32| (v as f32 + (toward - v as f32) * k).round() as u8;
    (0..=20)
        .map(|i| i as f32 / 20.0)
        .map(|k| prism_core::Rgba::rgb(step(c.r, k), step(c.g, k), step(c.b, k)))
        .find(|m| contrast(*m) >= 4.5)
        .unwrap_or(c)
}

/// Near black or white, whichever has more contrast on `c`: a pale Windows accent needs dark text.
pub fn on_accent(c: prism_core::Rgba) -> prism_core::Rgba {
    let dark = prism_core::Rgba::rgb(0x18, 0x18, 0x18);
    let l = luminance(c);
    let on_white = 1.05 / (l + 0.05);
    let on_dark = (l + 0.05) / (luminance(dark) + 0.05);
    if on_dark > on_white { dark } else { prism_core::Rgba::rgb(0xFF, 0xFF, 0xFF) }
}

/// WCAG relative luminance.
fn luminance(c: prism_core::Rgba) -> f32 {
    let lin = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast of `c` against white.
fn contrast_on_white(c: prism_core::Rgba) -> f32 {
    1.05 / (luminance(c) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_keep_the_others() {
        assert_eq!(with_letter("", 'S', true), "S");
        assert_eq!(with_letter("V", 'S', true), "VS");
        assert_eq!(with_letter("SV", 'S', true), "VS");
        assert_eq!(with_letter("sV", 'S', false), "V");
        assert_eq!(with_letter("S", 'S', false), "");
        assert_eq!(with_letter("V", 'S', false), "V");
    }

    #[test]
    fn a_setting_that_cannot_be_read_is_not_taken_for_one_never_set() {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_MORE_DATA};
        // Windows saying a value, or the key it would be under, isn't there: never set.
        assert_eq!(answered(ERROR_SUCCESS), Ok(true));
        assert_eq!(answered(ERROR_FILE_NOT_FOUND), Ok(false));
        // Anything else is no telling: not allowed to look, or more there than was read.
        // Nothing is noted from that, and nothing is written over it.
        assert_eq!(answered(ERROR_ACCESS_DENIED), Err(()));
        assert_eq!(answered(ERROR_MORE_DATA), Err(()));
        // And through Windows itself, under a key every profile has: a value nobody set, and
        // a key that isn't there.
        assert_eq!(value_at("Software", "Prism test: no such value"), Ok(None));
        assert_eq!(value_at("Software\\Prism test: no such key", "Anything"), Ok(None));
    }

    #[test]
    fn windows_says_which_build_it_is() {
        // Every Windows this runs on is at least 10 (build 10240).
        assert!(windows_build() >= 10240, "{}", windows_build());
    }
}
