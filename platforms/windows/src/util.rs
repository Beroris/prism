//! Small Win32 helpers shared across the host.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, GetMonitorInfoW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{FOLDERID_Pictures, FOLDERID_RoamingAppData, FOLDERID_Screenshots, KF_FLAG_CREATE, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW};
use windows::core::GUID;

pub const APP_NAME: &str = "Prism";

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// A `HWND` that can cross threads. Posting messages to it is safe from any thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SendHwnd(pub isize);
unsafe impl Send for SendHwnd {}
unsafe impl Sync for SendHwnd {}

impl SendHwnd {
    pub fn new(hwnd: HWND) -> Self {
        SendHwnd(hwnd.0 as isize)
    }
    pub fn get(self) -> HWND {
        HWND(self.0 as *mut _)
    }
    /// Post a message that carries nothing. False if the window has gone.
    pub fn post(self, message: u32) -> bool {
        unsafe { PostMessageW(Some(self.get()), message, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

/// Values on their way to a window's thread. A value waits here and the window is posted a plain
/// message telling it to look, so nothing crosses as a raw pointer in the message: a value for
/// a window that has gone is dropped rather than leaked, and a message from anywhere else finds
/// nothing to take instead of having its number read as a pointer.
pub struct Mailbox<T>(Mutex<VecDeque<T>>);

impl<T: Send> Mailbox<T> {
    pub const fn new() -> Self {
        Mailbox(Mutex::new(VecDeque::new()))
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, VecDeque<T>> {
        // A panic elsewhere while this was held leaves the queue itself intact.
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Leave `value` for the window and tell it with `message`. Each message stands for one
    /// value, which the window takes with [`Mailbox::take`].
    pub fn post(&self, to: SendHwnd, message: u32, value: T) {
        // Held from leaving the value to sending the message. Otherwise another thread's value
        // could arrive in between, and it would be that one taken back below, with this one
        // left for the other thread's message to find.
        let mut waiting = self.waiting();
        waiting.push_back(value);
        // Nobody will come for it if the message can't be sent. Taking it back keeps a value
        // for every message that was.
        let unsent = if to.post(message) { None } else { waiting.pop_back() };
        drop(waiting);
        drop(unsent);
    }

    /// The value the message that just arrived stands for, oldest first. `None` if the message
    /// didn't come from [`Mailbox::post`].
    pub fn take(&self) -> Option<T> {
        self.waiting().pop_front()
    }
}

pub fn known_folder(id: &GUID, create: bool) -> Option<PathBuf> {
    unsafe {
        let flags = if create { KF_FLAG_CREATE } else { KF_FLAG_DEFAULT };
        let p = SHGetKnownFolderPath(id, flags, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Whether the copy at `exe` is a portable one: its file name says so, as in
/// `Prism-1.0.0-Portable.exe`.
fn portable_name(exe: &Path) -> bool {
    exe.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).is_some_and(|stem| stem.contains("portable"))
}

/// Whether this copy is the portable one.
pub fn is_portable() -> bool {
    std::env::current_exe().is_ok_and(|exe| portable_name(&exe))
}

/// Where the copy of Prism at `exe` keeps its settings. A portable copy keeps them in a "Prism
/// settings" folder beside itself, so it leaves nothing in the user's profile. Any other copy
/// uses `%APPDATA%\Prism`.
pub fn data_dir_of(exe: &Path) -> PathBuf {
    if portable_name(exe)
        && let Some(folder) = exe.parent()
    {
        return folder.join(format!("{APP_NAME} settings"));
    }
    known_folder(&FOLDERID_RoamingAppData, false).unwrap_or_else(std::env::temp_dir).join(APP_NAME)
}

/// Whether two copies of Prism, by where their exes are, keep their settings in the same place.
pub fn share_settings(one: &Path, other: &Path) -> bool {
    let (one, other) = (data_dir_of(one), data_dir_of(other));
    // As Windows itself names the two folders, where both are there to be named, so that one
    // folder reached two ways (through a link, say) isn't taken for two. Both that way or
    // neither: the two spellings don't compare.
    let (one, other) = match (std::fs::canonicalize(&one), std::fs::canonicalize(&other)) {
        (Ok(one), Ok(other)) => (one, other),
        _ => (one, other),
    };
    one.to_string_lossy().eq_ignore_ascii_case(&other.to_string_lossy())
}

/// Where this copy's settings live (see [`data_dir_of`]). The folder may not be there yet:
/// [`data_dir`] makes it.
pub fn data_dir_path() -> PathBuf {
    data_dir_of(&std::env::current_exe().unwrap_or_default())
}

/// Where settings live, created if needed.
pub fn data_dir() -> PathBuf {
    let dir = data_dir_path();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Write `bytes` to `path` so that it's either all there or the file is as it was: into a file
/// beside it first, which then takes its place in one step. Losing power, or the disk filling
/// up, part-way can't leave half a file.
///
/// One case falls short of that. If the new file is written whole but can't take the old one's
/// place, because something else has the old one open in a way that stops it being replaced,
/// the old one is written over where it is. That isn't all-or-nothing, but by then the choice
/// is that or not saving at all, and there's known to be room on the disk.
///
/// Either way it's on the disk when this says it worked, not just on its way there: what's
/// saved here includes the note that has to outlive Prism stopping the moment after.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let on_disk = |file: &Path| {
        std::fs::File::create(file).and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
    };
    let temporary = temporary_beside(path);
    let result = on_disk(&temporary).and_then(|_| {
        // On Windows a rename replaces the file that's there in one step.
        std::fs::rename(&temporary, path).or_else(|not_replaced| on_disk(path).map_err(|_| not_replaced))
    });
    // Still there unless it took the real file's place.
    let _ = std::fs::remove_file(&temporary);
    result
}

/// A name beside `path` for a file on its way to replacing it. No two are the same: not from
/// another copy of Prism, and not from two threads of this one saving the same file at once,
/// which would otherwise write into each other's.
fn temporary_beside(path: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let turn = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{turn}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// The system Screenshots folder (Pictures\Screenshots), falling back to Pictures.
pub fn default_save_dir() -> PathBuf {
    known_folder(&FOLDERID_Screenshots, true)
        .or_else(|| known_folder(&FOLDERID_Pictures, false).map(|p| p.join("Screenshots")))
        .unwrap_or_else(|| std::env::temp_dir().join("Screenshots"))
}

pub fn cursor_pos() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

pub fn monitor_at(p: POINT) -> HMONITOR {
    unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) }
}

/// Monitor rectangle in virtual-screen pixels: (left, top, right, bottom).
pub fn monitor_rect(m: HMONITOR) -> (i32, i32, i32, i32) {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(m, &mut mi);
    }
    let r = mi.rcMonitor;
    (r.left, r.top, r.right, r.bottom)
}

/// Scale factor (1.0 at 96 DPI) of a monitor.
pub fn monitor_scale(m: HMONITOR) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    (x as f32 / 96.0).clamp(1.0, 4.0)
}

/// Local time for file names.
pub fn now_stamp() -> prism_core::naming::Stamp {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    prism_core::naming::Stamp { year: t.wYear, month: t.wMonth as u8, day: t.wDay as u8, hour: t.wHour as u8, minute: t.wMinute as u8, second: t.wSecond as u8 }
}

/// Open a file or folder with its default handler.
pub fn shell_open(target: &Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let t = wide_path(target);
    let verb = wide("open");
    unsafe {
        ShellExecuteW(None, windows::core::PCWSTR(verb.as_ptr()), windows::core::PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

/// Show a file selected in Explorer.
pub fn reveal_in_explorer(file: &Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let args = wide(&format!("/select,\"{}\"", file.display()));
    let exe = wide_path(&crate::windows_files::explorer());
    unsafe {
        ShellExecuteW(None, windows::core::PCWSTR::null(), windows::core::PCWSTR(exe.as_ptr()), windows::core::PCWSTR(args.as_ptr()), None, SW_SHOWNORMAL);
    }
}

/// Write a debug line to `%APPDATA%\Prism\log.txt` when `PRISM_LOG` is set.
/// Off by default: the app writes nothing to disk unless asked.
pub fn log(msg: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("PRISM_LOG").is_some()) {
        return;
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("log.txt")) {
        let _ = writeln!(f, "{msg}");
    }
}

/// Bring `hwnd` to the front with keyboard focus, even when Windows' foreground lock would
/// refuse. That happens when the request didn't come from input this process received, e.g.
/// Win+Shift+S caught by the keyboard hook. Attaching to the foreground thread's input queue for
/// a moment is the documented way to share its right to set the foreground.
pub fn force_foreground(hwnd: HWND) {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow};
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
            let _ = SetFocus(Some(hwnd));
            return;
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && windows::Win32::System::Threading::AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = windows::Win32::System::Threading::AttachThreadInput(me, fg_thread, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    const SHARE_READ: u32 = 1;
    const SHARE_WRITE: u32 = 2;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prism-util-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_replaced_whole_and_nothing_is_left_beside_it() {
        let dir = folder("whole");
        let file = dir.join("settings.json");
        write_atomic(&file, b"first").unwrap();
        write_atomic(&file, b"second, and longer").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second, and longer");
        assert_eq!(names(&dir), ["settings.json"]);
        // Nowhere to write: the failure is reported, and nothing is left behind.
        assert!(write_atomic(&dir.join("no such folder").join("settings.json"), b"x").is_err());
        assert_eq!(names(&dir), ["settings.json"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copies_are_told_apart_by_where_they_keep_their_settings() {
        let installed = Path::new(r"C:\Users\someone\AppData\Local\Programs\Prism\prism.exe");
        let built = Path::new(r"D:\src\prism\target\release\prism.exe");
        let portable = Path::new(r"D:\Tools\Prism-1.2.0-Portable.exe");
        // Anything that isn't portable uses the one folder in the profile.
        assert!(share_settings(installed, built));
        // A portable copy keeps its own, beside itself.
        assert_eq!(data_dir_of(portable), Path::new(r"D:\Tools\Prism settings"));
        assert!(!share_settings(portable, installed));
        // Another version in the same folder shares them, however the path is spelt.
        assert!(share_settings(portable, Path::new(r"d:\tools\Prism-1.3.0-Portable.exe")));
        assert!(!share_settings(portable, Path::new(r"D:\Other\Prism-1.2.0-Portable.exe")));
        // Mid-update, the copy that's running has been renamed out of the way.
        assert!(share_settings(portable, Path::new(r"D:\Tools\Prism-1.2.0-Portable.exe.old")));
    }

    #[test]
    fn one_settings_folder_reached_two_ways_is_one() {
        let dir = folder("linked");
        let (here, there) = (dir.join("here"), dir.join("there"));
        std::fs::create_dir_all(here.join("Prism settings")).unwrap();
        std::fs::create_dir_all(&there).unwrap();
        let (one, other) = (here.join("Prism-1.0.0-Portable.exe"), there.join("Prism-1.0.0-Portable.exe"));
        assert!(!share_settings(&one, &other), "two folders, each with settings of its own");
        // The second copy's settings folder is a link to the first's. A junction is the kind of
        // link that needs no special rights to make.
        let link = there.join("Prism settings");
        let made = std::process::Command::new(std::env::var_os("ComSpec").expect("where cmd.exe is"))
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(here.join("Prism settings"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        assert!(share_settings(&one, &other));
        // The link first, so that clearing up doesn't reach through it.
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_save_writes_to_a_file_of_its_own_first() {
        let file = Path::new("C:\\somewhere\\settings.json");
        let (one, other) = (temporary_beside(file), temporary_beside(file));
        assert_ne!(one, other);
        for temporary in [one, other] {
            assert_eq!(temporary.parent(), file.parent(), "beside it, so that taking its place is one step");
            assert_ne!(temporary, file);
        }
    }

    #[test]
    fn a_value_is_taken_back_when_its_message_cannot_be_sent() {
        let mailbox = Mailbox::<u32>::new();
        // No such window: handles are never odd.
        mailbox.post(SendHwnd(0x7fff_fff1), windows::Win32::UI::WindowsAndMessaging::WM_NULL, 7);
        assert_eq!(mailbox.take(), None);
    }

    #[test]
    fn a_file_something_else_has_open_is_still_saved_if_it_can_be() {
        let dir = folder("held");
        let file = dir.join("settings.json");
        std::fs::write(&file, b"as it was").unwrap();
        {
            // Open the way an editor or a sync tool might have it: others may read and write it,
            // but not replace or delete it.
            let _held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ | SHARE_WRITE).open(&file).unwrap();
            write_atomic(&file, b"new").unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), b"new");
            assert_eq!(names(&dir), ["settings.json"]);
        }
        {
            // Open so that nothing else may write to it at all: it can't be saved, and it's
            // left exactly as it was.
            let _held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(&file).unwrap();
            assert!(write_atomic(&file, b"newer").is_err());
            assert_eq!(std::fs::read(&file).unwrap(), b"new");
            assert_eq!(names(&dir), ["settings.json"]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
