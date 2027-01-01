//! Prism for macOS.
//!
//! `Prism [--region | --screen | --text | --last | --last-markup | --settings | --welcome | --quit] [--background]`
//!
//! One resident menu-bar process, with no Dock icon. Starting the binary again forwards the
//! command to it (no argument means a region capture) and exits, so other tools (a launcher, a
//! Stream Deck, a shell script) can trigger captures without a second process staying around.
//! Opening `Prism.app` again from Finder, which macOS doesn't start a second copy for, opens
//! Settings.

// Which AppKit calls the bindings mark unsafe changes from one version of them to the next.
#![allow(unused_unsafe)]

mod app;
mod capture;
mod clipboard;
mod crash;
mod dev;
mod hotkey;
mod menubar;
mod ocr;
mod overlay;
mod pixels;
mod settings_win;
mod standin;
mod surface;
mod system;
mod text;
mod toast;
mod ui;
mod util;
mod welcome;

use app::Command;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSNotificationSuspensionBehavior, NSObject, NSObjectProtocol, NSString};
use std::cell::Cell;
use util::{APP_NAME, BUNDLE_ID, ns};

unsafe extern "C" {
    fn flock(file: i32, operation: i32) -> i32;
}

/// The message a second start sends to the running copy.
fn message_name() -> Retained<NSString> {
    ns(&format!("{BUNDLE_ID}.command"))
}

enum Claim {
    /// This is the one running copy, for as long as the file is held. With no file, there was
    /// nowhere to put a lock.
    First(Option<std::fs::File>),
    /// Another copy is running.
    Running,
}

/// Claim to be the one running copy for this settings folder: a lock on a file in it, which
/// macOS lets go of by itself however Prism ends. If that folder can't be written to, the lock
/// goes in the user's own temporary folder. If nothing can be locked at all, Prism runs anyway:
/// two copies are less of a problem than one that quits without a word.
fn claim() -> Claim {
    use std::os::fd::AsRawFd;
    for path in [util::data_dir().join("instance.lock"), std::env::temp_dir().join(format!("{BUNDLE_ID}.lock"))] {
        let failed = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path) {
            Ok(file) => {
                // 2 is an exclusive lock, and 4 says not to wait for it.
                if unsafe { flock(file.as_raw_fd(), 2 | 4) } == 0 {
                    return Claim::First(Some(file));
                }
                let why = std::io::Error::last_os_error();
                if why.kind() == std::io::ErrorKind::WouldBlock {
                    return Claim::Running;
                }
                why
            }
            Err(why) => why,
        };
        util::log(&format!("can't lock {}: {failed}", path.display()));
    }
    Claim::First(None)
}

/// Hand a command to the running copy. It's addressed by the settings folder, so a test copy
/// with a folder of its own isn't answered by the real one.
fn forward(cmd: Command) {
    let to = ns(&format!("{}\t{}", util::data_dir_path().display(), cmd.as_str()));
    unsafe {
        NSDistributedNotificationCenter::defaultCenter().postNotificationName_object_userInfo_deliverImmediately(&message_name(), Some(&to), None, true);
    }
}

struct Launch {
    first: Cell<Option<Command>>,
    background: bool,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismAppDelegate"]
    #[ivars = Launch]
    struct AppDelegate;

    impl AppDelegate {
        /// A second start's command, from the other process.
        #[unsafe(method(forwarded:))]
        fn forwarded(&self, note: &NSNotification) {
            let Some(said) = unsafe { note.object() }.and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()) else { return };
            let Some((folder, command)) = said.split_once('\t') else { return };
            if std::path::Path::new(folder) != util::data_dir_path() {
                return;
            }
            // Run once this has returned, so the sender is long gone by the time the overlay opens.
            if let Some(cmd) = Command::parse(command) {
                util::later(move || app::run(cmd));
            }
        }

        /// A display was plugged in, taken away or rearranged.
        #[unsafe(method(screensChanged:))]
        fn screens_changed(&self, _note: &NSNotification) {
            capture::displays_changed();
        }
    }

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _note: &NSNotification) {
            let launch = self.ivars();
            crash::guarded(|| app::start(launch.first.take(), launch.background));
        }

        // Quit from the menu, or the user signing out: a capture that's still
        // being copied or saved is finished first.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, sender: &NSApplication) -> NSApplicationTerminateReply {
            if app::ready_to_quit() {
                return NSApplicationTerminateReply::TerminateNow;
            }
            let sender = sender.retain();
            app::when_ready_to_quit(0, move || sender.replyToApplicationShouldTerminate(true));
            NSApplicationTerminateReply::TerminateLater
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _note: &NSNotification) {
            crash::guarded(app::stop);
        }

        // Opened again from Finder or a launcher while running: there's no window to bring
        // forward, so show the one a person opening an app expects to find.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            crash::guarded(|| app::run(Command::Settings));
            true
        }

        // Closing Settings leaves Prism in the menu bar.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn terminate_after_last_window(&self, _app: &NSApplication) -> bool {
            false
        }
    }
);

fn menu_item(mtm: MainThreadMarker, title: &str, action: Sel, key: &str, flags: NSEventModifierFlags) -> Retained<NSMenuItem> {
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &ns(title), Some(action), &ns(key)) };
    item.setKeyEquivalentModifierMask(flags);
    item
}

/// What one item of the main menu says, does, and is pressed with.
struct Entry(&'static str, Sel, &'static str, NSEventModifierFlags);

/// The main menu's menus, with `None` for a dividing line.
///
/// Command-Q closes the window in front, as Command-W does. Prism is still there after that, in
/// the menu bar, where its own menu has Quit: somebody done with Settings isn't done with their
/// shortcuts. With no window in front, both do nothing.
fn main_menu_entries() -> [(&'static str, Vec<Option<Entry>>); 3] {
    let cmd = NSEventModifierFlags::Command;
    [
        (APP_NAME, vec![Some(Entry("Hide", sel!(hide:), "h", cmd)), Some(Entry("Close Window", sel!(performClose:), "q", cmd))]),
        (
            "Edit",
            vec![
                Some(Entry("Undo", sel!(undo:), "z", cmd)),
                Some(Entry("Redo", sel!(redo:), "z", cmd | NSEventModifierFlags::Shift)),
                None,
                Some(Entry("Cut", sel!(cut:), "x", cmd)),
                Some(Entry("Copy", sel!(copy:), "c", cmd)),
                Some(Entry("Paste", sel!(paste:), "v", cmd)),
                Some(Entry("Select All", sel!(selectAll:), "a", cmd)),
            ],
        ),
        ("Window", vec![Some(Entry("Close", sel!(performClose:), "w", cmd)), Some(Entry("Minimize", sel!(performMiniaturize:), "m", cmd))]),
    ]
}

/// The main menu. A menu-bar app never shows it, but it's where AppKit looks up what Command
/// keys do: without an Edit menu, Command-V wouldn't paste into Settings' text boxes.
fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(APP_NAME));
    for (title, entries) in main_menu_entries() {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(title));
        for entry in entries {
            match entry {
                Some(Entry(title, action, key, flags)) => menu.addItem(&menu_item(mtm, title, action, key, flags)),
                None => menu.addItem(&NSMenuItem::separatorItem(mtm)),
            }
        }
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
    }
    bar
}

/// Whether the menu-bar item is up.
fn menubar_shown() -> bool {
    menubar::is_shown()
}

/// Make the app object, with no Dock icon and no menu bar of its own.
fn application(mtm: MainThreadMarker) -> Retained<NSApplication> {
    let application = NSApplication::sharedApplication(mtm);
    application.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    application
}

const USAGE: &str = "\
Usage: Prism [command] [--background]

  --region        Capture a region (what happens with no command)
  --screen        Capture the whole screen
  --text          Copy the text in a region
  --last          Capture the last region again
  --last-markup   Choose the last region again, to mark up
  --settings      Open Settings
  --welcome       Show the welcome again
  --quit          Close Prism
  --background    Start Prism without opening anything
  --version       Say which version this is

The first start stays running, in the menu bar. Starting Prism again hands the command to the
copy that's running.";

/// The first argument that's neither a command nor a switch. macOS and Xcode can pass some of
/// their own, which are let through: `-psn_0_12345`, and settings such as `-AppleLanguages (en)`
/// with the value after them.
fn unknown(args: &[String]) -> Option<&String> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg.starts_with("-NS") || arg.starts_with("-Apple") {
            args.next();
        } else if Command::parse(arg).is_none() && arg != "--background" && !arg.starts_with("-psn_") {
            return Some(arg);
        }
    }
    None
}

pub fn main() {
    // First, so that whatever goes wrong from here on is written down.
    crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(mtm) = MainThreadMarker::new() else { return };

    // Switches for building and checking Prism, which need no running copy.
    if let Some(code) = dev::run(mtm, &args) {
        std::process::exit(code);
    }

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // Before anything is said to a running copy, which would otherwise start a capture.
    if let Some(unknown) = unknown(&args) {
        eprintln!("Prism doesn't know {unknown}. Try --help.");
        std::process::exit(2);
    }

    let command = args.iter().find_map(|a| Command::parse(a));
    let background = args.iter().any(|a| a == "--background");

    // One instance. A second start forwards its command and exits.
    let _running = match claim() {
        Claim::First(lock) => lock,
        Claim::Running => {
            if !background {
                forward(command.unwrap_or(Command::Region));
            }
            return;
        }
    };
    if command == Some(Command::Quit) {
        return;
    }

    let application = application(mtm);
    let delegate: Retained<AppDelegate> = {
        let delegate = AppDelegate::alloc(mtm).set_ivars(Launch { first: Cell::new(command), background });
        unsafe { msg_send![super(delegate), init] }
    };
    application.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*delegate)));
    application.setMainMenu(Some(&main_menu(mtm)));
    unsafe {
        let observer: &AnyObject = &delegate;
        NSDistributedNotificationCenter::defaultCenter().addObserver_selector_name_object_suspensionBehavior(
            observer,
            sel!(forwarded:),
            Some(&message_name()),
            None,
            // Straight away, even while Prism is in the background, which is always.
            NSNotificationSuspensionBehavior::DeliverImmediately,
        );
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(observer, sel!(screensChanged:), Some(objc2_app_kit::NSApplicationDidChangeScreenParametersNotification), None);
    }
    application.run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_argument_is_refused_and_macos_own_are_not() {
        let first = |args: &[&str]| unknown(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>()).cloned();
        for fine in [&[][..], &["--region"], &["--background"], &["--settings", "--background"], &["quit"], &["-psn_0_12345"], &["-AppleLanguages", "(en)"], &["--region", "-NSQuitAlwaysKeepsWindows", "NO"]] {
            assert_eq!(first(fine), None, "{fine:?}");
        }
        for (args, refused) in [(&["--draw-permission", "x.png"][..], "--draw-permission"), (&["--region", "--nonsense"], "--nonsense"), (&["regoin"], "regoin"), (&["--update"], "--update"), (&["-screeen"], "-screeen"), (&["-NSQuitAlwaysKeepsWindows", "NO", "--nonsense"], "--nonsense")] {
            assert_eq!(first(args).as_deref(), Some(refused));
        }
    }

    #[test]
    fn command_q_and_command_w_close_a_window_and_nothing_quits() {
        let entries: Vec<Entry> = main_menu_entries().into_iter().flat_map(|(_, entries)| entries).flatten().collect();
        for key in ["q", "w"] {
            let does: Vec<Sel> = entries.iter().filter(|e| e.2 == key).map(|e| e.1).collect();
            assert_eq!(does, [sel!(performClose:)], "Command-{key}");
        }
        assert!(entries.iter().all(|e| e.1 != sel!(terminate:)), "Quit is only in the menu-bar menu");
    }
}
