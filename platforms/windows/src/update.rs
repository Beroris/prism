//! New versions of Prism, from its releases on GitHub, installed with one click.
//!
//! Prism looks shortly after it starts and then once a day (Settings can turn that off), or
//! when asked in Settings. A newer version downloads straight away, in the background, and is
//! checked against the size and SHA-256 GitHub lists for it, both of which it must have. If
//! this copy of Prism is signed, the download must be signed by the same publisher as well
//! (see `signature`). Then a popup offers to install it. When that's accepted, which can be
//! days later, the file is opened so that nothing else can change it, all of that is checked
//! again through that one hold on it, and the hold is kept until Windows has it running:
//! the file that was checked is the file that's started.
//!
//! - The installed copy runs the new Setup in its update mode, with no window. Setup closes
//!   Prism, replaces the exe and starts the new version. Prism's hold ends there: Setup goes on
//!   to read the rest of itself from the same file, by name, after Prism has quit to be
//!   replaced, and nothing holds the file for it then.
//! - The portable copy swaps its own exe for the new one under the same name, so shortcuts to it
//!   keep working, and starts it. If it won't start, the old exe is put back. Whatever else
//!   goes wrong on the way, there's an exe under Prism's name at the end of it.
//! - Any other copy, such as a build from source, links to the release page instead.
//!
//! The check asks GitHub for the latest release and nothing else. Downloads come only from
//! github.com. Network work runs on a worker thread, which posts what it found to the main
//! window, so nothing here can hold up a capture.

use crate::util::{Mailbox, SendHwnd, wide};
use prism_core::update::{self as feed, Download, Kind, Release};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL, WINHTTP_PROTOCOL_FLAG_HTTP2,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::Win32::Storage::FileSystem::{FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, WM_APP};
use windows::core::PCWSTR;

/// The version this copy compares against. A test build can pretend to be older.
pub const CURRENT: &str = match option_env!("PRISM_TEST_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
/// For testing the whole path without publishing: a local copy of GitHub's answer, whose files'
/// addresses start `https://github.com/local/` and are read from beside it. Never set for a
/// release.
const TEST_FEED: Option<&str> = option_env!("PRISM_TEST_FEED");

/// The worker's news, posted to the main window.
pub const WM_UPDATE: u32 = WM_APP + 5;
/// The first look, a little after starting, then a tick every hour that looks once a day.
pub const CHECK_TIMER: usize = 21;
/// A popup waiting for a capture to finish.
pub const PROMPT_TIMER: usize = 22;
const FIRST_CHECK_MS: u32 = 8_000;
const TICK_MS: u32 = 60 * 60 * 1000;
const PROMPT_RETRY_MS: u32 = 4_000;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The installer's AppId, which Windows lists the installed app under.
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6F1C2B7E-4D3A-4E8B-9C21-5A7D0F3B8E64}_is1";
/// The installed copy's download waits here, in Windows' temp folder.
const DOWNLOAD_FOLDER: &str = "Prism update";
/// Passed to the new portable copy with the old one's process id, so it waits for it to go.
pub const AFTER_UPDATE_ARG: &str = "--after-update";
/// Passed by Setup when it starts Prism again after an update.
pub const UPDATED_ARG: &str = "--updated";

/// Where an update has got to, for Settings, the tray and the popup.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    UpToDate,
    /// A newer version is coming down.
    Downloading(String),
    /// Downloaded and checked: one click installs it.
    Ready(String),
    /// Newer, but this copy can't install it: the release page has it.
    Available(String),
    Installing,
    Failed(String),
}

struct Updater {
    main: HWND,
    kind: Kind,
    phase: Phase,
    /// Asked for in Settings, so a failure is shown rather than kept quiet.
    manual: bool,
    last_check: Option<SystemTime>,
    /// The downloaded version, waiting to be installed, and what it was checked against.
    staged: Option<Staged>,
    page: String,
    /// The version the popup has offered, so it's offered once.
    offered: Option<String>,
    /// A version that came down whole and was turned away by the signature rule. It isn't
    /// downloaded again: that would end the same way, every hour.
    refused: Option<String>,
    cleaned: bool,
}

thread_local! {
    static UPDATER: RefCell<Option<Updater>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Updater) -> R) -> Option<R> {
    UPDATER.with(|u| u.borrow_mut().as_mut().map(f))
}

/// A downloaded version on disk, with the size and SHA-256 the release lists for it. It sits
/// there until the user clicks Install, which can be much later, so it's checked against these
/// again at that moment: what gets run is what was downloaded, not whatever is at that path by
/// then.
#[derive(Clone, Debug, PartialEq)]
struct Staged {
    file: PathBuf,
    size: u64,
    sha256: String,
}

/// What the worker found.
enum Event {
    Found(Release),
    UpToDate,
    Failed(String),
    Downloaded(Staged),
    DownloadFailed(String),
    /// Downloaded, and not to be installed: why.
    Refused(String),
    /// The worker panicked. The crash file has what happened.
    Crashed,
}

/// Why a download isn't waiting to be installed.
#[derive(Debug, PartialEq)]
enum NotStaged {
    /// Something that may well pass: no connection, a full disk, a download cut short.
    Failed(String),
    /// It came down whole, and the signature rule turned it away.
    Refused(String),
}

impl From<String> for NotStaged {
    fn from(why: String) -> NotStaged {
        NotStaged::Failed(why)
    }
}

/// Whether to download `release` for this kind of copy: when the copy installs updates itself,
/// the release has a file for it, and that version hasn't already been turned away.
fn worth_fetching(kind: Kind, release: &Release, refused: Option<&str>) -> bool {
    kind.installs_itself() && release.download.is_some() && refused != Some(release.version.as_str())
}

/// The worker's news, on its way to the main window.
static EVENTS: Mailbox<Event> = Mailbox::new();

// --- On the main thread ---------------------------------------------------------------------

/// Sets up the updater for the main window, and the first look a little later.
pub fn start(main: HWND) {
    let kind = this_copy();
    UPDATER.with(|u| {
        *u.borrow_mut() = Some(Updater {
            main,
            kind,
            phase: Phase::Idle,
            manual: false,
            last_check: None,
            staged: None,
            page: feed::RELEASES_PAGE.to_string(),
            offered: None,
            refused: None,
            cleaned: false,
        })
    });
    unsafe {
        SetTimer(Some(main), CHECK_TIMER, FIRST_CHECK_MS, None);
    }
}

/// Where the update has got to.
pub fn phase() -> Phase {
    with(|u| u.phase.clone()).unwrap_or(Phase::Idle)
}

/// The main window's timers that are the updater's.
pub fn on_timer(id: usize) {
    let Some(main) = with(|u| u.main) else { return };
    match id {
        CHECK_TIMER => unsafe {
            let _ = KillTimer(Some(main), CHECK_TIMER);
            SetTimer(Some(main), CHECK_TIMER, TICK_MS, None);
            let wanted = crate::app::settings_snapshot().is_none_or(|s| s.check_updates);
            // By the clock on the wall, so a day asleep counts.
            let due = with(|u| u.last_check.is_none_or(|at| at.elapsed().map_or(true, |since| since >= DAY))).unwrap_or(false);
            if wanted && due {
                begin(false);
            }
        },
        PROMPT_TIMER => unsafe {
            let _ = KillTimer(Some(main), PROMPT_TIMER);
            offer();
        },
        _ => {}
    }
}

/// Look now, as asked in Settings. With a version already downloaded, offer it again.
pub fn check_now() {
    if matches!(phase(), Phase::Ready(_)) {
        with(|u| u.offered = None);
        offer();
        return;
    }
    begin(true);
}

fn begin(manual: bool) {
    let Some((main, kind, clean, refused)) = with(|u| {
        if matches!(u.phase, Phase::Checking | Phase::Downloading(_) | Phase::Ready(_) | Phase::Installing) {
            return None;
        }
        u.phase = Phase::Checking;
        u.manual = manual;
        u.last_check = Some(SystemTime::now());
        // By the first look, a Setup that started this copy has long finished: what it left
        // can go.
        let clean = !std::mem::replace(&mut u.cleaned, true);
        Some((SendHwnd::new(u.main), u.kind, clean, u.refused.clone()))
    })
    .flatten() else {
        return;
    };
    changed();
    let post = move |event: Event| EVENTS.post(main, WM_UPDATE, event);
    let started = std::thread::Builder::new().name("update".into()).spawn(move || {
        let work = crate::crash::guard(|| {
            if clean {
                clean_up();
            }
            match check(kind) {
                Err(e) => post(Event::Failed(e)),
                Ok(None) => post(Event::UpToDate),
                Ok(Some(release)) => {
                    let download = release.download.clone().filter(|_| worth_fetching(kind, &release, refused.as_deref()));
                    post(Event::Found(release));
                    if let Some(download) = download {
                        post(match fetch(kind, &download) {
                            Ok(staged) => Event::Downloaded(staged),
                            Err(NotStaged::Failed(e)) => Event::DownloadFailed(e),
                            Err(NotStaged::Refused(e)) => Event::Refused(e),
                        });
                    }
                }
            }
        });
        if work.is_none() {
            post(Event::Crashed);
        }
    });
    if started.is_err() {
        post(Event::Failed("Couldn't start looking for updates. Try again.".into()));
    }
}

/// The worker's news arrived.
pub fn on_message() {
    let Some(event) = EVENTS.take() else { return };
    if matches!(event, Event::Crashed) {
        with(|u| {
            u.phase = if u.manual { Phase::Failed("Something went wrong while looking. Try again.".into()) } else { Phase::Idle };
        });
        changed();
        crate::crash::report("The update check");
        return;
    }
    if let Event::Refused(why) = &event {
        crate::util::log(&format!("update: {why}"));
        // It's there to be had from the release page, and that's where it stays: said once,
        // and not fetched again.
        let told = with(|u| match &u.phase {
            Phase::Downloading(version) => {
                let version = version.clone();
                u.refused = Some(version.clone());
                u.phase = Phase::Available(version.clone());
                Some((version, u.page.clone()))
            }
            _ => None,
        })
        .flatten();
        changed();
        if let Some((version, page)) = told {
            crate::toast::show_for(
                &format!("Prism {version} wasn't installed"),
                why,
                None,
                None,
                crate::toast::Click::Open(PathBuf::from(page)),
                crate::toast::ATTENTION_MS,
            );
        }
        return;
    }
    let offer_it = with(|u| {
        match event {
            Event::Found(release) => {
                crate::util::log(&format!("update: found {}", release.version));
                u.page = release.page.clone();
                u.phase = if worth_fetching(u.kind, &release, u.refused.as_deref()) {
                    Phase::Downloading(release.version)
                } else {
                    Phase::Available(release.version)
                };
            }
            Event::UpToDate => {
                crate::util::log("update: up to date");
                u.phase = Phase::UpToDate;
            }
            Event::Downloaded(staged) => {
                crate::util::log(&format!("update: downloaded {}", staged.file.display()));
                if let Phase::Downloading(v) = &u.phase {
                    u.phase = Phase::Ready(v.clone());
                    u.staged = Some(staged);
                    return true;
                }
            }
            // Dealt with above.
            Event::Crashed | Event::Refused(_) => {}
            Event::Failed(e) | Event::DownloadFailed(e) => {
                crate::util::log(&format!("update: {e}"));
                if u.manual {
                    u.phase = Phase::Failed(e);
                } else {
                    // No connection or GitHub being busy will pass: stay quiet and look again
                    // in an hour.
                    u.phase = Phase::Idle;
                    u.last_check = None;
                }
            }
        }
        false
    })
    .unwrap_or(false);
    changed();
    if offer_it {
        offer();
    }
}

/// Settings and the tray show the news.
fn changed() {
    crate::settings_win::refresh();
}

/// The popup that offers to install the downloaded version, once. It waits while a capture
/// is on the screen, so it's never in one.
fn offer() {
    let Some((main, version)) = with(|u| match &u.phase {
        Phase::Ready(v) if u.offered.as_ref() != Some(v) => Some((u.main, v.clone())),
        _ => None,
    })
    .flatten() else {
        return;
    };
    if crate::overlay::current().is_some() {
        unsafe {
            SetTimer(Some(main), PROMPT_TIMER, PROMPT_RETRY_MS, None);
        }
        return;
    }
    with(|u| u.offered = Some(version.clone()));
    crate::toast::show_update(&version);
}

/// Installs the downloaded version, and quits so it can take over.
pub fn install() {
    let Some((kind, staged)) = with(|u| match (&u.phase, &u.staged) {
        (Phase::Ready(_), Some(staged)) => Some((u.kind, staged.clone())),
        _ => None,
    })
    .flatten() else {
        // Nothing downloaded for this copy: the release page has it.
        if let Phase::Available(_) = phase() {
            open_page();
        }
        return;
    };
    crate::util::log(&format!("update: installing {}", staged.file.display()));
    match start_install(kind, &staged) {
        Ok(()) => {
            with(|u| u.phase = Phase::Installing);
            changed();
            crate::app::run(crate::app::Command::Quit);
        }
        Err(NotStarted { why, keep }) => {
            // Whatever is there isn't going to be run: clear it away, and look again next time.
            if !keep {
                let _ = std::fs::remove_file(&staged.file);
            }
            with(|u| {
                u.phase = Phase::Failed(why.clone());
                u.staged = None;
                u.offered = None;
                u.last_check = None;
            });
            changed();
            crate::toast::show("Couldn't update Prism", &why, None, None, crate::toast::Click::None);
        }
    }
}

/// The new version's release page, with its notes.
pub fn open_page() {
    let page = with(|u| u.page.clone()).unwrap_or_else(|| feed::RELEASES_PAGE.to_string());
    if page.starts_with(feed::DOWNLOADS_FROM) {
        crate::util::shell_open(Path::new(&page));
    }
}

/// The notes for the version now running.
pub fn this_version_page() -> PathBuf {
    PathBuf::from(format!("{}Beroris/prism/releases/tag/v{}", feed::DOWNLOADS_FROM, env!("CARGO_PKG_VERSION")))
}

// --- On the worker ---------------------------------------------------------------------------

fn check(kind: Kind) -> Result<Option<Release>, String> {
    let body = get(feed::LATEST_RELEASE, true, 1 << 20)?;
    feed::parse_release(&body, kind, CURRENT)
}

/// Downloads `d`, checks it, and puts it where this kind of copy installs it from.
fn fetch(kind: Kind, d: &Download) -> Result<Staged, NotStaged> {
    let destination = download_path(kind, d)?;
    let body = get(&d.url, false, d.size as usize).map_err(|e| {
        if e.starts_with("Couldn't reach") { "Couldn't download the update. Check your connection.".to_string() } else { e }
    })?;
    matches_release(&body, d.size, &d.sha256)?;
    let cant_save = |folder: &Path| format!("Couldn't save the update in {}.", folder.display());
    let folder = destination.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(|_| cant_save(folder))?;
    let partial = sibling(&destination, ".part");
    std::fs::write(&partial, &body).map_err(|_| cant_save(folder))?;
    let _ = std::fs::remove_file(&destination);
    if std::fs::rename(&partial, &destination).is_err() {
        let _ = std::fs::remove_file(&partial);
        return Err(cant_save(folder).into());
    }
    // Checked where it now is, on the disk, rather than as it came over the network: that file
    // is what will be installed. And signed by whoever signed this copy, when this copy is.
    if let Err(why) = checked(&destination, d.size, &d.sha256, crate::signature::own(), false) {
        let _ = std::fs::remove_file(&destination);
        return Err(why);
    }
    Ok(Staged { file: destination, size: d.size, sha256: d.sha256.clone() })
}

/// Whether `body` is the file the release lists: the size and SHA-256 GitHub gives for it, both
/// of which every download must have, and a Windows program at all.
fn matches_release(body: &[u8], size: u64, sha256: &str) -> Result<(), String> {
    if body.len() as u64 != size {
        return Err("The download was cut short. Try again.".into());
    }
    if sha256_hex(body).as_deref() != Some(sha256) {
        return Err("The download didn't match the release. Try again.".into());
    }
    if !body.starts_with(b"MZ") {
        return Err("The download wasn't a program. Try again.".into());
    }
    Ok(())
}

/// Opens `file` to read, in a way that stops anything else writing to it, replacing it, moving
/// it or deleting it until it's let go. With `to_move`, this hold on it, and no other, can
/// still move it: see [`move_held`].
fn hold(file: &Path, to_move: bool) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    const GENERIC_READ: u32 = 0x8000_0000;
    const DELETE: u32 = 0x0001_0000;
    let mut how = std::fs::OpenOptions::new();
    how.read(true).share_mode(SHARE_READ);
    if to_move {
        how.access_mode(GENERIC_READ | DELETE);
    }
    how.open(file)
}

/// Takes hold of a downloaded version (see [`hold`]) and checks it, through that hold: that
/// it's the file its release lists, by size and SHA-256, and that its signature lets it replace
/// a copy signed as `own` is. Both answers are about the bytes behind the one handle, which
/// can't change while it's held. So a caller that keeps the handle until Windows has started
/// the file knows that the file it checked is the one that was started, whatever was done to
/// it meanwhile.
///
/// This is done when the file comes down, and again when it's installed, which can be days
/// later.
fn checked(file: &Path, size: u64, sha256: &str, own: &crate::signature::Signature, to_move: bool) -> Result<std::fs::File, NotStaged> {
    use std::io::{Read, Seek};
    let changed = || NotStaged::Failed("The downloaded update isn't as it was when it was checked. It'll be downloaded again.".to_string());
    let mut held = hold(file, to_move).map_err(|_| changed())?;
    let mut body = Vec::with_capacity(size as usize);
    // One byte past the size is enough to know it's grown.
    (&mut held).take(size + 1).read_to_end(&mut body).map_err(|_| changed())?;
    matches_release(&body, size, sha256).map_err(|_| changed())?;
    drop(body);
    // Back to the start for Windows' reading of the signature, so that it doesn't rest on
    // Windows finding its own way there from the end.
    held.rewind().map_err(|_| changed())?;
    crate::signature::update_allowed(own, &crate::signature::of_open(&held, file)).map_err(|why| NotStaged::Refused(why.to_string()))?;
    Ok(held)
}

/// Moves the file that `held` is to `to`, where there must be nothing yet. By the handle, not
/// by the name the file had: what moves is the very file that's open. `held` must be a hold
/// that can move it (see [`hold`]), and goes on holding it in its new place.
fn move_held(held: &std::fs::File, to: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let name_bytes = std::mem::size_of_val(name.as_slice());
    // Windows wants the new name straight after a small header, in one block. It's made of
    // whole u64s so that the header at its start is lined up as its type needs, and zeroed, so
    // the name ends in the zero Windows looks for.
    let size = std::mem::size_of::<FILE_RENAME_INFO>() + name_bytes;
    let mut block = vec![0u64; size.div_ceil(8)];
    unsafe {
        let info = block.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).FileNameLength = name_bytes as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(), name.len());
        SetFileInformationByHandle(HANDLE(held.as_raw_handle()), FileRenameInfo, info.cast(), size as u32).is_ok()
    }
}

pub(crate) fn sha256_hex(data: &[u8]) -> Option<String> {
    let mut out = [0u8; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    status.is_ok().then(|| out.iter().map(|b| format!("{b:02x}")).collect())
}

/// Closes a WinHTTP handle when it goes.
struct Net(*mut c_void);

impl Drop for Net {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// GETs `url` over HTTPS, following redirects, with no more than `limit` bytes back.
fn get(url: &str, api: bool, limit: usize) -> Result<Vec<u8>, String> {
    if let Some(feed_file) = TEST_FEED {
        return test_get(feed_file, url);
    }
    let offline = || "Couldn't reach GitHub. Check your connection.".to_string();
    let rest = url.strip_prefix("https://").ok_or_else(offline)?;
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, format!("/{path}")),
        None => (rest, "/".to_string()),
    };
    unsafe {
        let agent = wide(&format!("Prism/{}", env!("CARGO_PKG_VERSION")));
        let session = Net(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(offline());
        }
        // Each step gives up rather than wait for ever: resolving, connecting, sending, and
        // each read.
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
        let _ = WinHttpSetOption(Some(session.0), WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL, Some(&WINHTTP_PROTOCOL_FLAG_HTTP2.to_le_bytes()));
        let host = wide(host);
        let connection = Net(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0));
        if connection.0.is_null() {
            return Err(offline());
        }
        let (verb, path) = (wide("GET"), wide(&path));
        let request = Net(WinHttpOpenRequest(connection.0, PCWSTR(verb.as_ptr()), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if request.0.is_null() {
            return Err(offline());
        }
        let headers: Vec<u16> =
            if api { "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n" } else { "" }.encode_utf16().collect();
        WinHttpSendRequest(request.0, (!headers.is_empty()).then_some(&headers[..]), None, 0, 0, 0).map_err(|_| offline())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| offline())?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|_| offline())?;
        match status {
            200 => {}
            404 => return Err("Couldn't find Prism's releases on GitHub.".into()),
            403 | 429 => return Err("GitHub is busy. Try again later.".into()),
            other => return Err(format!("GitHub answered {other}. Try again later.")),
        }
        let mut body = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr() as *mut c_void, chunk.len() as u32, &mut read)
                .map_err(|_| "The download stopped. Check your connection and try again.".to_string())?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > limit {
                return Err("GitHub sent more than the release lists. Try again later.".into());
            }
        }
        Ok(body)
    }
}

/// [`get`] for a test build: GitHub's answer and the files come from a folder.
fn test_get(feed_file: &str, url: &str) -> Result<Vec<u8>, String> {
    std::thread::sleep(Duration::from_millis(300));
    let path = if url == feed::LATEST_RELEASE {
        PathBuf::from(feed_file)
    } else {
        let name = url.strip_prefix("https://github.com/local/").filter(|n| feed::is_plain_file_name(n)).ok_or("Not a test file.")?;
        Path::new(feed_file).with_file_name(name)
    };
    std::fs::read(path).map_err(|_| "Couldn't reach GitHub. Check your connection.".to_string())
}

// --- Installing -------------------------------------------------------------------------------

/// Where this kind of copy keeps the new version until it's installed.
fn download_path(kind: Kind, d: &Download) -> Result<PathBuf, String> {
    match kind {
        Kind::Installed => Ok(std::env::temp_dir().join(DOWNLOAD_FOLDER).join(&d.name)),
        // Beside the exe, so moving it into place can't fail for being on another drive.
        Kind::Portable => std::env::current_exe().map(|exe| sibling(&exe, ".new")).map_err(|_| "Couldn't find where Prism is.".to_string()),
        Kind::Other => Err("This copy of Prism can't update itself.".into()),
    }
}

/// `path` with `suffix` added to its whole file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// An install that didn't start.
#[derive(Debug, PartialEq)]
struct NotStarted {
    why: String,
    /// Leave the download where it is. Set when it may be the only copy of the new version
    /// that's left: see [`swap_back`].
    keep: bool,
}

impl From<String> for NotStarted {
    fn from(why: String) -> NotStarted {
        NotStarted { why, keep: false }
    }
}

impl From<&str> for NotStarted {
    fn from(why: &str) -> NotStarted {
        why.to_string().into()
    }
}

/// Starts installing the downloaded version, once it has been checked again: its size, its
/// SHA-256 and its signature, all through one hold on the file that's kept until Windows has
/// been given it to run. Prism quits straight after. If this fails, the copy that's running
/// is as a rule still the one in place, and the download is cleared away to be fetched again.
fn start_install(kind: Kind, staged: &Staged) -> Result<(), NotStarted> {
    let own = crate::signature::own();
    let why = |not_staged| match not_staged {
        NotStaged::Failed(why) | NotStaged::Refused(why) => why,
    };
    match kind {
        Kind::Installed => {
            let held = checked(&staged.file, staged.size, &staged.sha256, own, false).map_err(why)?;
            // Setup's update mode keeps the user's choices as they are, shows nothing, and
            // starts Prism again when it's done. The file stays held until Setup is running.
            std::process::Command::new(&staged.file)
                .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/UPDATE"])
                .spawn()
                .map_err(|_| "Couldn't start the installer. Try again.".to_string())?;
            drop(held);
        }
        Kind::Portable => {
            let exe = std::env::current_exe().map_err(|_| "Couldn't find where Prism is.".to_string())?;
            // Held in the way that lets this hold, and nothing else, move it. It's moved into
            // place by that hold and stays held there, so the file Windows is then asked to
            // run is the one that was checked, with no moment in between when it could be
            // another.
            let held = checked(&staged.file, staged.size, &staged.sha256, own, true).map_err(why)?;
            swap_in(&exe, &held)?;
            let started = std::process::Command::new(&exe).args([AFTER_UPDATE_ARG, &std::process::id().to_string(), "--background"]).spawn();
            if started.is_err() {
                // Put back as it was, so that this copy is still the one in place.
                let undone = swap_back(&exe, &held, &staged.file);
                drop(held);
                return Err(match undone {
                    // Trying again fetches the new version again.
                    Undone::Yes => "Couldn't start the new version. Try again.".into(),
                    Undone::NewInPlace => NotStarted { why: "Couldn't start the new version. Quit Prism and open it again to use it.".into(), keep: true },
                    Undone::Neither => NotStarted {
                        why: format!("Couldn't start the new version, or put this one back under its name. The new version is at {}.", staged.file.display()),
                        keep: true,
                    },
                });
            }
            drop(held);
        }
        Kind::Other => return Err("This copy of Prism can't update itself.".into()),
    }
    Ok(())
}

/// Puts the new version, `held`, where `exe` is, keeping the old one as "….old" until it has
/// quit. Windows lets a running exe be renamed, though not deleted. `held` is a hold that can
/// move the file (see [`hold`]), and still has it afterwards.
fn swap_in(exe: &Path, held: &std::fs::File) -> Result<(), String> {
    let old = sibling(exe, ".old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|_| "Couldn't make room for the new version.".to_string())?;
    if !move_held(held, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err("Couldn't put the new version in place.".into());
    }
    Ok(())
}

/// How undoing a swap went: see [`swap_back`].
#[derive(Debug, PartialEq, Eq)]
enum Undone {
    /// As it was before: the old exe under its name, the new one where it was downloaded to.
    Yes,
    /// The new exe is under Prism's name, so opening Prism runs it. The old one is "….old".
    NewInPlace,
    /// Nothing is under Prism's name. The new exe is where it was downloaded to.
    Neither,
}

/// Undoes [`swap_in`], for a new version that wouldn't start: the new exe, still `held`, goes
/// back to `staged`, where it was downloaded to, and the old one gets its name back.
///
/// What matters most is that there's an exe under Prism's name afterwards. If the new one can't
/// be moved out, it stays. If the old one then won't take its name back, the new one is moved
/// in again rather than leaving the name empty.
fn swap_back(exe: &Path, held: &std::fs::File, staged: &Path) -> Undone {
    if !move_held(held, staged) {
        return Undone::NewInPlace;
    }
    // The name is free again, and the old exe is the running one, which Windows lets be renamed.
    if std::fs::rename(sibling(exe, ".old"), exe).is_ok() {
        return Undone::Yes;
    }
    if move_held(held, exe) { Undone::NewInPlace } else { Undone::Neither }
}

/// Run first thing at startup, before Prism checks it's the only copy. After a portable update
/// it waits for the old version to quit, so the new one isn't turned away as a second copy, and
/// removes it. Says whether this start follows an update.
pub fn finish_update(args: &[String]) -> bool {
    if let Some(at) = args.iter().position(|a| a == AFTER_UPDATE_ARG) {
        if let Some(pid) = args.get(at + 1).and_then(|id| id.parse::<u32>().ok()) {
            wait_for_exit(pid, 10_000);
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(sibling(&exe, ".old"));
        }
        return true;
    }
    args.iter().any(|a| a == UPDATED_ARG)
}

fn wait_for_exit(pid: u32, ms: u32) {
    unsafe {
        if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(process, ms);
            let _ = CloseHandle(process);
        }
    }
}

/// Clears what an update left: the old portable exe, a download that never finished, and the
/// Setup that ran.
fn clean_up() {
    if let Ok(exe) = std::env::current_exe() {
        for suffix in [".old", ".new", ".new.part"] {
            let leftover = sibling(&exe, suffix);
            if leftover.exists() {
                let _ = std::fs::remove_file(leftover);
            }
        }
    }
    let folder = std::env::temp_dir().join(DOWNLOAD_FOLDER);
    if folder.exists() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// How this copy updates: by the portable name, or by being where Setup installed Prism.
fn this_copy() -> Kind {
    if crate::util::is_portable() {
        return Kind::Portable;
    }
    let Some(installed) = crate::system::read_string(UNINSTALL_KEY, "InstallLocation") else { return Kind::Other };
    let same = |a: &Path, b: &Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    };
    match std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        Some(folder) if same(folder, Path::new(installed.trim())) => Kind::Installed,
        _ => Kind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_standard() {
        assert_eq!(sha256_hex(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_hex(b"").unwrap(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    /// A stand-in for a program: it starts the way Windows programs do.
    const PROGRAM: &[u8] = b"MZ and then the rest of a program";

    #[test]
    fn a_download_must_match_the_release_exactly() {
        let sha = sha256_hex(PROGRAM).unwrap();
        assert_eq!(matches_release(PROGRAM, PROGRAM.len() as u64, &sha), Ok(()));
        // Cut short, padded, changed, and listed with another file's checksum.
        assert!(matches_release(&PROGRAM[..10], PROGRAM.len() as u64, &sha).is_err());
        assert!(matches_release(PROGRAM, PROGRAM.len() as u64 + 1, &sha).is_err());
        let mut changed = PROGRAM.to_vec();
        changed[5] ^= 1;
        assert!(matches_release(&changed, PROGRAM.len() as u64, &sha).is_err());
        assert!(matches_release(PROGRAM, PROGRAM.len() as u64, &sha256_hex(b"other").unwrap()).is_err());
        // The right size and checksum, but not a program.
        let text = b"<html>Not found</html>";
        assert!(matches_release(text, text.len() as u64, &sha256_hex(text).unwrap()).is_err());
    }

    #[test]
    fn a_version_that_was_turned_away_is_not_downloaded_again() {
        let download = Download { name: "Prism-9.9.9-Setup.exe".into(), url: "https://github.com/local/Prism-9.9.9-Setup.exe".into(), size: 1, sha256: "0".repeat(64) };
        let release = Release { version: "9.9.9".into(), page: String::new(), download: Some(download) };
        assert!(worth_fetching(Kind::Installed, &release, None));
        assert!(worth_fetching(Kind::Portable, &release, Some("9.9.8")), "an older version turned away doesn't stop a newer one");
        assert!(!worth_fetching(Kind::Installed, &release, Some("9.9.9")));
        assert!(!worth_fetching(Kind::Other, &release, None), "a copy that can't install it links to the page");
        assert!(!worth_fetching(Kind::Installed, &Release { download: None, ..release.clone() }, None));
        // What can pass and what can't are told apart, so only the first is tried again.
        assert_eq!(NotStaged::from("no connection".to_string()), NotStaged::Failed("no connection".into()));
    }

    use crate::signature::Signature;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prism-update-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A real program that nobody signed: this test's own.
    fn unsigned_program() -> Vec<u8> {
        std::fs::read(std::env::current_exe().unwrap()).unwrap()
    }

    #[test]
    fn a_download_changed_on_disk_is_not_installed() {
        let dir = folder("staged");
        let file = dir.join("Prism-9.9.9-Setup.exe");
        let program = unsigned_program();
        std::fs::write(&file, &program).unwrap();
        let staged = Staged { file: file.clone(), size: program.len() as u64, sha256: sha256_hex(&program).unwrap() };
        let check = |own: &Signature| checked(&staged.file, staged.size, &staged.sha256, own, false);
        let unsigned = Signature::Unsigned;
        {
            // As downloaded: it passes, and while it's held nothing can change, move or remove it.
            let held = check(&unsigned).unwrap();
            assert!(std::fs::write(&file, b"MZ something else").is_err(), "written to while held");
            assert!(std::fs::remove_file(&file).is_err(), "deleted while held");
            assert!(std::fs::rename(&file, dir.join("elsewhere.exe")).is_err(), "moved while held");
            drop(held);
        }
        // The signature is asked about at this point too, not only when the file came down: a
        // copy that's signed doesn't take an unsigned file, however well it matches.
        let signed = Signature::Signed { subject: "CN=Someone".into(), authority: "0".repeat(64) };
        assert!(matches!(check(&signed), Err(NotStaged::Refused(_))));
        // Changed, keeping its size. Then longer, then gone.
        let mut changed = program.clone();
        *changed.last_mut().unwrap() ^= 1;
        std::fs::write(&file, &changed).unwrap();
        assert!(matches!(check(&unsigned), Err(NotStaged::Failed(_))));
        std::fs::write(&file, [program.as_slice(), b"more"].concat()).unwrap();
        assert!(check(&unsigned).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(check(&unsigned).is_err());
        // And installing refuses before anything is run.
        assert!(start_install(Kind::Installed, &staged).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_portable_swap_keeps_the_name() {
        let dir = folder("swap");
        let exe = dir.join("Prism-1.0.0-Portable.exe");
        let new = sibling(&exe, ".new");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        let held = hold(&new, true).unwrap();
        swap_in(&exe, &held).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(sibling(&exe, ".old")).unwrap(), b"old");
        assert!(!new.exists());
        drop(held);
        // A new version that can't be moved into place: the one that was there goes back.
        std::fs::write(&new, b"newer").unwrap();
        let cannot_move = hold(&new, false).unwrap();
        assert!(swap_in(&exe, &cannot_move).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        drop(cannot_move);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_version_that_will_not_start_is_taken_out_again() {
        let dir = folder("swap-back");
        let exe = dir.join("Prism-1.0.0-Portable.exe");
        let new = sibling(&exe, ".new");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        let held = hold(&new, true).unwrap();
        swap_in(&exe, &held).unwrap();
        assert_eq!(swap_back(&exe, &held, &new), Undone::Yes);
        // As it was before: the old exe under its name, and the new one where it came down.
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(std::fs::read(&new).unwrap(), b"new");
        assert!(!sibling(&exe, ".old").exists());
        assert!(std::fs::remove_file(&new).is_err(), "and still held");
        drop(held);
        // So trying again goes as the first time did.
        let held = hold(&new, true).unwrap();
        swap_in(&exe, &held).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn there_is_always_an_exe_under_the_name() {
        let dir = folder("swap-stuck");
        let exe = dir.join("Prism-1.0.0-Portable.exe");
        let new = sibling(&exe, ".new");
        let old = sibling(&exe, ".old");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        let held = hold(&new, true).unwrap();
        swap_in(&exe, &held).unwrap();
        // Something else has the old exe open, a virus scanner say, so it can't be renamed back.
        let scanner = hold(&old, false).unwrap();
        assert_eq!(swap_back(&exe, &held, &new), Undone::NewInPlace);
        // The new one went back in rather than leave the name empty, and nothing is lost.
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        assert!(!new.exists());
        drop((scanner, held));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The build's signing test, as for `signature`: with `PRISM_TEST_SIGNED_FILE` set to a
    /// really signed program, the whole of an update's check passes for it, through the one
    /// hold: read to its end for the size and SHA-256, and then its signature. Skipped when it
    /// isn't set.
    #[test]
    fn a_signed_download_passes_its_signature_check_through_the_hold() {
        use crate::signature::{self, Signature};
        let Some(file) = std::env::var_os("PRISM_TEST_SIGNED_FILE") else { return };
        let file = Path::new(&file);
        let body = std::fs::read(file).unwrap();
        let (size, sha256) = (body.len() as u64, sha256_hex(&body).unwrap());
        let own = signature::of(file);
        assert!(matches!(own, Signature::Signed { .. }), "{} isn't validly signed: {own:?}", file.display());
        // A copy signed by the same publisher takes it, and an unsigned copy does too.
        assert!(checked(file, size, &sha256, &own, false).is_ok());
        assert!(checked(file, size, &sha256, &Signature::Unsigned, false).is_ok());
        // A copy signed by somebody else doesn't.
        let other = Signature::Signed { subject: "CN=Somebody Else".into(), authority: "0".repeat(64) };
        assert!(matches!(checked(file, size, &sha256, &other, false), Err(NotStaged::Refused(_))));
    }

    /// The portable update, with a real program standing in for the new version: it's held,
    /// moved into place by that hold, and run from there while still held.
    #[test]
    fn the_file_that_was_held_is_the_one_that_runs() {
        let dir = folder("held");
        let exe = dir.join("Prism-1.0.0-Portable.exe");
        let new = sibling(&exe, ".new");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::copy(std::env::var_os("ComSpec").expect("where cmd.exe is"), &new).unwrap();
        let held = hold(&new, true).unwrap();
        // Nothing else can put another file in its place: not by writing to it, removing it,
        // or moving it away to make room.
        assert!(std::fs::OpenOptions::new().write(true).open(&new).is_err());
        assert!(std::fs::remove_file(&new).is_err());
        assert!(std::fs::rename(&new, dir.join("elsewhere.exe")).is_err());
        swap_in(&exe, &held).unwrap();
        // The same goes for it where it is now, and Windows runs it from there all the same.
        assert!(std::fs::OpenOptions::new().write(true).open(&exe).is_err());
        assert!(std::fs::remove_file(&exe).is_err());
        assert!(std::fs::rename(&exe, dir.join("elsewhere.exe")).is_err());
        let ran = std::process::Command::new(&exe).args(["/d", "/c", "exit 7"]).status().expect("it runs while held");
        assert_eq!(ran.code(), Some(7));
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
