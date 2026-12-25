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

        // Quit from the menu or by Command-Q, or the user signing out: a capture that's still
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

/// The main menu. A menu-bar app never shows it, but it's where AppKit looks up what Command
/// keys do: without an Edit menu, Command-V wouldn't paste into Settings' text boxes.
fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let cmd = NSEventModifierFlags::Command;
    let bar = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(APP_NAME));
    let add = |title: &str, items: Vec<Retained<NSMenuItem>>| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(title));
        for item in &items {
            menu.addItem(item);
        }
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
    };
    add(APP_NAME, vec![menu_item(mtm, &format!("Hide {APP_NAME}"), sel!(hide:), "h", cmd), menu_item(mtm, &format!("Quit {APP_NAME}"), sel!(terminate:), "q", cmd)]);
    add(
        "Edit",
        vec![
            menu_item(mtm, "Undo", sel!(undo:), "z", cmd),
            menu_item(mtm, "Redo", sel!(redo:), "z", cmd | NSEventModifierFlags::Shift),
            NSMenuItem::separatorItem(mtm),
            menu_item(mtm, "Cut", sel!(cut:), "x", cmd),
            menu_item(mtm, "Copy", sel!(copy:), "c", cmd),
            menu_item(mtm, "Paste", sel!(paste:), "v", cmd),
            menu_item(mtm, "Select All", sel!(selectAll:), "a", cmd),
        ],
    );
    add("Window", vec![menu_item(mtm, "Close", sel!(performClose:), "w", cmd), menu_item(mtm, "Minimize", sel!(performMiniaturize:), "m", cmd)]);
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

pub fn main() {
    // First, so that whatever goes wrong from here on is written down.
    crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(mtm) = MainThreadMarker::new() else { return };

    // Switches for building and checking Prism, which need no running copy.
    if let Some(code) = dev::run(mtm, &args) {
        std::process::exit(code);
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
