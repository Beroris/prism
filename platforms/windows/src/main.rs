//! Prism for Windows.
//!
//! `prism.exe [--region | --screen | --text | --settings | --welcome | --update | --quit] [--background]`
//!
//! One resident tray process. Starting the exe again forwards the command to it (no argument
//! means a region capture), so other tools — a launcher, a Stream Deck, a shortcut — can trigger
//! captures without a second process staying around.
//!
//! `prism.exe --restore-keys` is for the uninstaller: it closes a running Prism that shares
//! this copy's settings, gives Print Screen and Win+Shift+S back to Windows as they were before
//! Prism took them, and exits.

#![windows_subsystem = "windows"]

mod a11y;
mod app;
mod capture;
mod clipboard;
mod crash;
mod hotkey;
mod import;
mod keyhook;
mod ocr;
mod overlay;
mod settings_win;
mod signature;
mod system;
mod text;
mod toast;
mod tray;
mod update;
mod util;
mod windows_files;

use app::{COPYDATA_TAG, Command, MAIN_CLASS};
// The drawing kit the overlay is drawn with, which Settings and the popups draw with too.
use prism_overlay::ui;
use util::wide;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, DispatchMessageW, FindWindowW, GetMessageW, GetWindowThreadProcessId, MSG, SendMessageTimeoutW,
    SMTO_ABORTIFHUNG, TranslateMessage, WM_COPYDATA,
};
use windows::core::PCWSTR;

fn main() {
    // Before anything has Windows load a DLL.
    windows_files::only_system_dlls();
    // Next, so that whatever goes wrong from here on is written down.
    crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--restore-keys") {
        // For the uninstaller: give Print Screen and Win+Shift+S back to Windows as they were.
        std::process::exit(restore_keys());
    }

    if let Some(i) = args.iter().position(|a| a == "--selftest-render") {
        let script = args.get(i + 1).cloned().unwrap_or_default();
        let out = args.get(i + 2).cloned().unwrap_or_else(|| "overlay.png".into());
        std::process::exit(selftest_render(&script, &out));
    }

    if let Some(i) = args.iter().position(|a| a == "--preview-update-popup") {
        // --preview-update-popup <out.png> [scale] : the offer to install an update, off-screen.
        let out = args.get(i + 1).cloned().unwrap_or_else(|| "update.png".into());
        let scale = args.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
        std::process::exit(toast::preview_update(std::path::Path::new(&out), scale));
    }

    if let Some(i) = args.iter().position(|a| a == "--preview-settings") {
        // --preview-settings <page>[-recording|-problem|-saved] <out.png> : render Settings off-screen.
        let what = args.get(i + 1).cloned().unwrap_or_default();
        let out = args.get(i + 2).cloned().unwrap_or_else(|| "settings.png".into());
        std::process::exit(settings_win::preview(&what, std::path::Path::new(&out)));
    }

    if let Some(i) = args.iter().position(|a| a == "--selftest-ocr") {
        // --selftest-ocr x y w h out.txt : read text from a screen region into a file.
        let n: Vec<i32> = args[i + 1..].iter().take(4).filter_map(|s| s.parse().ok()).collect();
        let out = args.get(i + 5).cloned().unwrap_or_else(|| "ocr.txt".into());
        let Some(img) = (n.len() == 4).then(|| capture::grab(prism_core::IRect::new(n[0], n[1], n[2], n[3]), false)).flatten() else {
            std::process::exit(2)
        };
        let t = std::time::Instant::now();
        let r = ocr::recognize(&img);
        let _ = std::fs::write(&out, format!("{:?}\n{}", t.elapsed(), r.unwrap_or_else(|e| format!("ERROR {e}"))));
        std::process::exit(0);
    }

    let command = args.iter().find_map(|a| Command::parse(a));
    let background = args.iter().any(|a| a == "--background");
    // After an update, the old version may still be on its way out: wait for it first, so this
    // copy isn't taken for a second one.
    let updated = update::finish_update(&args);

    // One instance. A second start forwards its command and exits.
    let mutex_name = wide("Local\\Prism.Instance");
    let _mutex = unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if !background {
            forward(command.unwrap_or(Command::Region));
        }
        return;
    }
    if command == Some(Command::Quit) {
        return;
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let Some(hwnd) = app::create_window() else { return };
    app::start(hwnd, command, background, updated);

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if settings_win::eats_key(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            // A problem caught where there was no window to close for it is said here.
            crash::report_caught();
        }
    }
}

/// `--restore-keys`. A running Prism is closed first: it's the one holding the keys, and would
/// go on thinking it had them. Unless it's some other copy with settings of its own, such as
/// the installed Prism when this is a portable one: what that copy took and noted is its own
/// business, and it's left running.
fn restore_keys() -> i32 {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let mutex_name = wide("Local\\Prism.Instance");
    let running = || match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(mutex_name.as_ptr())) } {
        Ok(mutex) => {
            unsafe {
                let _ = CloseHandle(mutex);
            }
            true
        }
        Err(_) => false,
    };
    if running() && !running_copy_is_another() {
        forward(Command::Quit);
        // It saves its settings on the way out, which have to be on the disk before they're read.
        for _ in 0..50 {
            if !running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    app::restore_keys()
}

/// Whether the Prism that's running is a copy that keeps its settings somewhere other than this
/// one does. False if there's no telling, and then it's taken for this copy.
fn running_copy_is_another() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    let class = wide(MAIN_CLASS);
    unsafe {
        let Ok(window) = FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) else { return false };
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut name = [0u16; 1024];
        let mut len = name.len() as u32;
        let found = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(name.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        let Ok(mine) = std::env::current_exe() else { return false };
        let theirs = std::path::PathBuf::from(String::from_utf16_lossy(&name[..len as usize]));
        // As Windows itself names them, so that one folder reached two ways (a short name, a
        // mapped drive) isn't taken for two. Both that way or neither: the two spellings
        // don't compare.
        let same = match (std::fs::canonicalize(&theirs), std::fs::canonicalize(&mine)) {
            (Ok(theirs), Ok(mine)) => util::share_settings(&theirs, &mine),
            _ => util::share_settings(&theirs, &mine),
        };
        found && !same
    }
}

/// Hand a command to the running instance.
fn forward(cmd: Command) {
    let class = wide(MAIN_CLASS);
    unsafe {
        let Ok(target) = FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) else { return };
        // We were just started by the user, so we may give focus away: let the running instance
        // bring its overlay to the front.
        let mut pid = 0u32;
        GetWindowThreadProcessId(target, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        let payload = cmd.as_str().as_bytes();
        let cds = COPYDATASTRUCT { dwData: COPYDATA_TAG, cbData: payload.len() as u32, lpData: payload.as_ptr() as *mut _ };
        let _ = SendMessageTimeoutW(target, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 2000, None);
    }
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
