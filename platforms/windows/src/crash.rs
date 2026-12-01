//! When something inside Prism goes wrong.
//!
//! A panic is written to `crash.txt` beside the settings: what happened, where, and in which
//! version. Every panic is, up to a limit for one run, though only as far as the file can be
//! written: if it can't be opened or added to, that panic goes unrecorded, since there's
//! nowhere else to put it. Nothing is sent anywhere. Then, as far as it can, Prism carries on:
//!
//! - Every window procedure runs inside [`guard`]. A panic there closes the window it happened
//!   in (a capture, Settings, a popup) and says so, and the tray app, its shortcuts and whatever
//!   else is open stay as they were. Without the guard a panic can't cross back into Windows,
//!   so Rust ends the whole process on the spot.
//! - So do the two other places Windows calls into: answering a screen reader, and the keyboard
//!   hook. There's no window to close for those, nor for the main window, which is the tray
//!   app itself. The call fails, or the key goes on its way, or that one message is lost, and
//!   Prism says it ran into a problem and is still running (see [`report_caught`]).
//! - A worker thread that panics reports back instead of quietly never answering.
//! - A panic nobody was told about, because it ended Prism or Prism was closed first, is
//!   mentioned the next time it starts.
//!
//! A fault in something that repeats, such as a timer, could otherwise fill the file and the
//! screen: in one run only so many are written down, and popups about them are spaced out and
//! stop after a few. Whatever was written down with no popup to go with it is mentioned at the
//! next start.

use crate::util::{APP_NAME, data_dir, now_stamp};
use std::cell::Cell;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

const FILE: &str = "crash.txt";
/// Ends an entry the user has been told about, so it's only brought up once.
const SHOWN: &str = "(shown)";
/// The file starts again past this, so it can't grow without end.
const MAX_BYTES: u64 = 64 * 1024;
/// How many panics one run writes down. The first few say what's wrong; hundreds more of the
/// same would only push them out of the file.
const MAX_ENTRIES: u32 = 20;
/// Written once, when the run's panics pass [`MAX_ENTRIES`].
const NO_MORE: &str = "More went wrong after this in the same run. It wasn't written down, to keep this file short.\r\n";
/// Popups about problems come no closer together than this.
const POPUP_GAP: Duration = Duration::from_secs(30);
/// How many popups about problems one run puts up. A fault that keeps coming back has been
/// said by then, and the file has the rest.
const MAX_POPUPS: u32 = 5;

/// How many panics this run has had.
static PANICS: AtomicU32 = AtomicU32::new(0);
/// Something has been written to the file that the user hasn't been told about yet.
static UNTOLD: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Telling the user about one problem is under way. A second one inside that is kept to
    /// the file, so a fault in the popup itself can't go round in circles.
    static REPORTING: Cell<bool> = const { Cell::new(false) };
    /// When the last popup about a problem went up.
    static LAST_POPUP: Cell<Option<Instant>> = const { Cell::new(None) };
    /// How many have gone up in this run.
    static POPUPS: Cell<u32> = const { Cell::new(0) };
    /// A panic on this thread has been written down and nobody has been told yet. Where a
    /// window was closed for it, that's said there and then. This is for the rest: see
    /// [`report_caught`].
    static UNTOLD_HERE: Cell<bool> = const { Cell::new(false) };
}

/// What the file gets for one panic.
#[derive(Debug, PartialEq, Eq)]
enum Note {
    Entry,
    NoMore,
    Nothing,
}

/// What to write for a run's `n`th panic, counting from 0.
fn note_for(n: u32) -> Note {
    match n {
        n if n < MAX_ENTRIES => Note::Entry,
        MAX_ENTRIES => Note::NoMore,
        _ => Note::Nothing,
    }
}

pub fn file() -> PathBuf {
    data_dir().join(FILE)
}

/// Write every panic to the crash file. Call once, first thing.
pub fn install() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_else(|| "an unknown place".into());
        // A panic's message is one of these two kinds of text.
        let said = info.payload();
        let message = said.downcast_ref::<&str>().copied().or_else(|| said.downcast_ref::<String>().map(String::as_str)).unwrap_or("no message");
        match note_for(PANICS.fetch_add(1, Ordering::Relaxed)) {
            Note::Entry => record(&entry(thread.name().unwrap_or("unnamed"), &place, message)),
            Note::NoMore => record(NO_MORE),
            Note::Nothing => return,
        }
        UNTOLD.store(true, Ordering::Relaxed);
        // A thread that's being taken down has nowhere to keep this, and no loop to read it.
        let _ = UNTOLD_HERE.try_with(|untold| untold.set(true));
    }));
}

/// One entry: when, which version on which Windows, and what happened where.
fn entry(thread: &str, place: &str, message: &str) -> String {
    let t = now_stamp();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {APP_NAME} {}, Windows build {}\r\n  on the {thread} thread at {place}\r\n  {message}\r\n",
        t.year,
        t.month,
        t.day,
        t.hour,
        t.minute,
        t.second,
        env!("CARGO_PKG_VERSION"),
        crate::system::windows_build(),
    )
}

fn record(text: &str) {
    let path = file();
    let start_again = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES);
    let opened = std::fs::OpenOptions::new().create(true).append(!start_again).write(true).truncate(start_again).open(path);
    if let Ok(mut f) = opened {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Whether the file's last entry is one the user hasn't been told about.
fn unseen(text: &str) -> bool {
    text.lines().rev().find(|line| !line.trim().is_empty()).is_some_and(|last| last.trim() != SHOWN)
}

/// Run a window procedure's work. If it panics, the panic stops here rather than ending the
/// process, and `None` comes back so the caller can close what broke.
pub fn guard<R>(work: impl FnOnce() -> R) -> Option<R> {
    // The state a panic leaves half-changed belongs to the window that's about to be closed.
    catch_unwind(AssertUnwindSafe(work)).ok()
}

/// Tell the user that `what` ("The capture", "Settings") was closed after a problem. The details
/// are already in the crash file, which the popup opens.
pub fn report(what: &str) {
    tell(&format!("{what} ran into a problem"), &format!("{APP_NAME} closed it and is still running. Click to see what happened."));
}

/// If a panic was caught on this thread where there was no window to close for it, say so now.
/// It's in the crash file already, and without this the first anyone would hear of it is the
/// next start. The message loop calls this between one message and the next, and the main
/// window calls it for a panic of its own.
pub fn report_caught() {
    if take_untold() {
        tell(&format!("{APP_NAME} ran into a problem"), "It's still running. Click to see what happened.");
    }
}

/// Whether a panic on this thread is still waiting to be mentioned. Asking takes it: it's
/// brought up once, even if the popup for it is what goes wrong next.
fn take_untold() -> bool {
    UNTOLD_HERE.replace(false)
}

/// Whether another popup about a problem is called for, after `shown` of them in this run, the
/// last of them `since_last` ago. One has just said it, or enough have: another on top for the
/// same fault, over and over, would tell the user nothing more.
fn popup_due(shown: u32, since_last: Option<Duration>) -> bool {
    shown < MAX_POPUPS && since_last.is_none_or(|gap| gap >= POPUP_GAP)
}

/// Put up the popup about a problem, and mark the crash file as seen.
fn tell(title: &str, body: &str) {
    if REPORTING.replace(true) {
        return;
    }
    let due = popup_due(POPUPS.get(), LAST_POPUP.get().map(|at| at.elapsed()));
    // Showing the popup is itself guarded: if that's what's broken, the file still has it.
    let went_up = due
        && guard(|| {
            let up = crate::toast::show_for(title, body, None, None, crate::toast::Click::Open(file()), crate::toast::LIFE_MS);
            if up {
                LAST_POPUP.set(Some(Instant::now()));
                POPUPS.set(POPUPS.get() + 1);
            }
            up
        })
        .unwrap_or(false);
    // Marked as seen only by a popup that went up, and once for all that's been written since
    // the last mark. What's written while popups are held back may be some other fault than
    // the one just said: it stays unmarked, for the next popup or the next start to mention.
    if went_up && UNTOLD.swap(false, Ordering::Relaxed) {
        record(&format!("{SHOWN}\r\n"));
    }
    // What this thread had waiting has been said. Or the popup is what's broken, and asking
    // for it again would only go round in circles: the file has it either way.
    UNTOLD_HERE.set(false);
    REPORTING.set(false);
}

/// At startup: if something went wrong in Prism's last run that nobody was told about, say so.
/// Most often that's a crash that ended it. Returns whether it did. If the popup can't be put
/// up, it's left for the next start.
pub fn report_last_run() -> bool {
    let Ok(text) = std::fs::read_to_string(file()) else { return false };
    if !unseen(&text) {
        return false;
    }
    let went_up = crate::toast::show_for(
        &format!("{APP_NAME} ran into a problem last time"),
        "Click to see what happened. Nothing has been sent anywhere.",
        None,
        None,
        crate::toast::Click::Open(file()),
        crate::toast::LIFE_MS,
    );
    if went_up {
        record(&format!("{SHOWN}\r\n"));
    }
    went_up
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_says_what_where_and_which_version() {
        let e = entry("main", "src\\overlay.rs:12", "index out of bounds");
        assert!(e.contains(env!("CARGO_PKG_VERSION")) && e.contains("src\\overlay.rs:12") && e.contains("index out of bounds") && e.contains("main thread"));
        assert!(e.ends_with("\r\n"));
    }

    #[test]
    fn a_crash_is_brought_up_once() {
        let crash = entry("main", "a.rs:1", "boom");
        assert!(unseen(&crash));
        assert!(!unseen(&format!("{crash}{SHOWN}\r\n")));
        // A newer one after an old one that was shown.
        assert!(unseen(&format!("{crash}{SHOWN}\r\n{crash}")));
        assert!(!unseen("") && !unseen("\r\n \r\n"));
    }

    #[test]
    fn a_caught_panic_is_brought_up_once_in_the_run() {
        assert!(!take_untold(), "nothing has gone wrong on this thread");
        // What the panic hook does, without the real one writing to the user's crash file.
        UNTOLD_HERE.set(true);
        assert!(take_untold());
        assert!(!take_untold(), "and not again for the same one");
    }

    #[test]
    fn popups_about_a_fault_that_repeats_are_spaced_out_and_then_stop() {
        assert!(popup_due(0, None), "the first is always said");
        assert!(!popup_due(1, Some(Duration::from_secs(1))), "one has just said it");
        assert!(popup_due(1, Some(POPUP_GAP)));
        assert!(popup_due(MAX_POPUPS - 1, Some(POPUP_GAP)));
        assert!(!popup_due(MAX_POPUPS, Some(Duration::from_secs(24 * 60 * 60))), "enough have, however long ago");
    }

    #[test]
    fn a_fault_that_repeats_is_written_down_only_so_often() {
        assert_eq!(note_for(0), Note::Entry);
        assert_eq!(note_for(MAX_ENTRIES - 1), Note::Entry);
        assert_eq!(note_for(MAX_ENTRIES), Note::NoMore, "said once that the rest is left out");
        assert_eq!(note_for(MAX_ENTRIES + 1), Note::Nothing);
        assert_eq!(note_for(u32::MAX), Note::Nothing);
        // The last word is an entry like any other to the next start: it's brought up once.
        assert!(unseen(NO_MORE));
        assert!(!unseen(&format!("{NO_MORE}{SHOWN}\r\n")));
    }

    #[test]
    fn a_guarded_panic_stops_at_the_guard() {
        // Quiet for this test: the real hook would write to the user's crash file.
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let caught = guard(|| -> u32 { panic!("on purpose") });
        std::panic::set_hook(hook);
        assert_eq!(caught, None);
        assert_eq!(guard(|| 7), Some(7));
    }
}
