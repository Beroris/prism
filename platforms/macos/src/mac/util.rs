//! Small things everything else leans on: where files live, writing them whole, the time, and
//! getting back onto the main thread.

use objc2::AnyThread;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSArray, NSString, NSURL, NSUserDefaults};
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "Prism";
/// The bundle identifier `scripts/package-macos.sh` gives the app. Also names the message a
/// second start sends to the running copy.
pub const BUNDLE_ID: &str = "com.beroris.prism";

pub fn ns(text: &str) -> objc2::rc::Retained<NSString> {
    NSString::from_str(text)
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Where settings live: `~/Library/Application Support/Prism`. `PRISM_DATA_DIR` names another
/// folder, which is how a test copy runs beside the real one without touching its settings. The
/// folder may not be there yet: [`data_dir`] makes it.
pub fn data_dir_path() -> PathBuf {
    match std::env::var_os("PRISM_DATA_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home().join("Library/Application Support").join(APP_NAME),
    }
}

/// Where settings live, created if needed.
pub fn data_dir() -> PathBuf {
    let dir = data_dir_path();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// `~/Pictures` and the like, written the way a person would.
pub fn tilde(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// A path as typed into Settings: a leading `~` is the home folder.
pub fn expand_tilde(text: &str) -> PathBuf {
    let text = text.trim();
    match text.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().join(&rest[1..]),
        _ => PathBuf::from(text),
    }
}

/// Where macOS saves its own screenshots: the folder chosen in the Screenshot app's Options
/// menu, which is the Desktop unless it was changed.
pub fn default_save_dir() -> PathBuf {
    let chosen = unsafe {
        NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&ns("com.apple.screencapture")))
            .and_then(|defaults| defaults.stringForKey(&ns("location")))
            .map(|location| expand_tilde(&location.to_string()))
    };
    chosen.filter(|dir| dir.is_dir()).unwrap_or_else(|| home().join("Desktop"))
}

/// Write `bytes` to `path` so that it's either all there or the file is as it was: into a file
/// beside it first, which then takes its place in one step. Losing power, or the disk filling
/// up, part-way can't leave half a file. It's on the disk when this says it worked, not just on
/// its way there.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let temporary = temporary_beside(path);
    let written = std::fs::File::create(&temporary).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    // A rename replaces the file that's there in one step.
    let result = written.and_then(|_| std::fs::rename(&temporary, path));
    // Still there unless it took the real file's place.
    let _ = std::fs::remove_file(&temporary);
    result
}

/// A name beside `path` for a file on its way to replacing it. No two are the same: not from
/// another copy of Prism, and not from two threads of this one saving the same file at once.
fn temporary_beside(path: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let turn = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{turn}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// The C library's broken-down time, as macOS lays it out.
#[repr(C)]
struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    isdst: i32,
    gmtoff: std::ffi::c_long,
    zone: *const std::ffi::c_char,
}

unsafe extern "C" {
    fn time(out: *mut i64) -> i64;
    fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
}

/// Local time for file names.
pub fn now_stamp() -> prism_core::naming::Stamp {
    let mut tm = Tm { sec: 0, min: 0, hour: 0, mday: 1, mon: 0, year: 70, wday: 0, yday: 0, isdst: 0, gmtoff: 0, zone: std::ptr::null() };
    unsafe {
        let now = time(std::ptr::null_mut());
        localtime_r(&now, &mut tm);
    }
    prism_core::naming::Stamp {
        year: (tm.year + 1900) as u16,
        month: (tm.mon + 1) as u8,
        day: tm.mday as u8,
        hour: tm.hour as u8,
        minute: tm.min as u8,
        second: tm.sec as u8,
    }
}

fn file_url(path: &Path) -> objc2::rc::Retained<NSURL> {
    NSURL::fileURLWithPath(&ns(&path.to_string_lossy()))
}

/// Open a file or folder with its default app.
pub fn open_path(target: &Path) {
    NSWorkspace::sharedWorkspace().openURL(&file_url(target));
}

/// Open a web page, or a pane of System Settings.
pub fn open_url(url: &str) {
    if let Some(url) = NSURL::URLWithString(&ns(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Show a file selected in Finder.
pub fn reveal_in_finder(file: &Path) {
    let urls = NSArray::from_retained_slice(&[file_url(file)]);
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
}

/// Run `work` on the main thread, soon. For worker threads handing their results back.
pub fn on_main(work: impl FnOnce() + Send + 'static) {
    dispatch2::DispatchQueue::main().exec_async(work);
}

thread_local! {
    /// Work for the main thread to do once it's back at its run loop: see [`later`].
    static LATER: std::cell::RefCell<Vec<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Run `work` on the main thread once whatever is running now has returned to the run loop.
/// For the main thread itself, to put off what mustn't happen in the middle of something: a
/// window can't be freed from inside its own event.
pub fn later(work: impl FnOnce() + 'static) {
    LATER.with(|queue| queue.borrow_mut().push(Box::new(work)));
    on_main(|| {
        // Taken out first, so that work which asks for more work finds the queue free.
        let waiting = LATER.with(|queue| std::mem::take(&mut *queue.borrow_mut()));
        for work in waiting {
            super::crash::guarded(work);
        }
    });
}

/// Run `work` on the main thread after `seconds`. Call from the main thread.
pub fn after(seconds: f64, work: impl FnOnce() + 'static) {
    use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
    let work = std::cell::Cell::new(Some(work));
    let fire = block2::RcBlock::new(move |_timer: std::ptr::NonNull<NSTimer>| {
        if let Some(work) = work.take() {
            super::crash::guarded(work);
        }
    });
    unsafe {
        let timer = NSTimer::timerWithTimeInterval_repeats_block(seconds, false, &fire);
        // In the common modes, so that it comes round while a menu or a panel is up too.
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
}

/// The version of macOS, as "15.2".
pub fn os_version() -> String {
    let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    format!("{}.{}", v.majorVersion, v.minorVersion)
}

/// Whether this copy runs from inside `Prism.app`. A bare binary, as `cargo run` makes, can't
/// be a login item.
pub fn in_app_bundle() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.parent().is_some_and(|dir| dir.ends_with("Contents/MacOS")))
}

/// Write a debug line to `log.txt` beside the settings when `PRISM_LOG` is set.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tilde_is_the_home_folder_both_ways() {
        assert_eq!(expand_tilde("~"), home());
        assert_eq!(expand_tilde(" ~/Pictures/Shots "), home().join("Pictures/Shots"));
        assert_eq!(expand_tilde("/Volumes/Work"), PathBuf::from("/Volumes/Work"));
        // Only a tilde on its own names the home folder: this is some other folder's name.
        assert_eq!(expand_tilde("~shots"), PathBuf::from("~shots"));
        assert_eq!(tilde(&home().join("Desktop")), "~/Desktop");
        assert_eq!(tilde(&home()), "~");
        assert_eq!(tilde(Path::new("/Volumes/Work")), "/Volumes/Work");
    }

    #[test]
    fn a_file_is_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("prism-util-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        write_atomic(&file, b"first").unwrap();
        write_atomic(&file, b"second").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        // Nothing is left beside it.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert!(write_atomic(&dir.join("no such folder").join("x"), b"x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_time_is_a_real_one() {
        let t = now_stamp();
        assert!(t.year >= 2024 && (1..=12).contains(&t.month) && (1..=31).contains(&t.day) && t.hour < 24 && t.minute < 60);
    }

    #[test]
    fn screenshots_go_to_a_folder_that_is_there() {
        assert!(default_save_dir().is_dir());
    }
}
