//! The welcome on first start, and the note about Screen Recording.
//!
//! Both are one small window. The welcome covers the two things someone new has to know: the
//! shortcut, and that macOS wants their say-so before Prism may see the screen. The note is the
//! same window with only the second part, shown when a capture is asked for and Prism isn't
//! allowed yet. Giving the permission is the user's to do, in System Settings: Prism opens the
//! right pane, watches for it while the window is up, and carries on when it's given.

use super::app;
use super::ui::{self, Heard, Listens, Page, RecorderButton, Row, rect};
use super::util::{APP_NAME, ns};
use super::{capture, hotkey, system, toast, util};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSControl, NSControlStateValueOff, NSControlStateValueOn, NSImageView, NSSwitch, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSTimer};
use prism_core::Image;
use std::cell::{Cell, RefCell};

const WIDTH: f64 = 520.0;

const OPEN_SETTINGS: isize = 1;
const DONE: isize = 2;
const AUTOSTART: isize = 3;
/// The description of the Screen Recording row.
const PERMISSION: isize = 10;
/// The description of the shortcut row.
const SHORTCUT: isize = 11;

/// For when the switch looks on and macOS still refuses. It remembers which build it allowed, by
/// how the build is signed, and one signed differently isn't it. Turning the switch off and on
/// again keeps what it remembered. Removing Prism from the list doesn't.
const ALREADY_ON: &str = "Already switched on there? macOS may be remembering an earlier copy of Prism. Select Prism in the list, remove it with the minus button, then come back here, choose Open System Settings and turn Prism on.";

const SHORTCUT_ABOUT: &str = "Press it anywhere, in any app, to capture a region or a window.";

struct State {
    window: RefCell<Option<Retained<NSWindow>>>,
    /// The whole welcome, or only the note about Screen Recording.
    whole: bool,
    abouts: RefCell<Vec<ui::About>>,
    recorder: RefCell<Option<Retained<RecorderButton>>>,
    allow: RefCell<Option<Retained<objc2_app_kit::NSButton>>>,
    watch: RefCell<Option<Retained<NSTimer>>>,
    /// The user has been sent to System Settings, so it's worth looking the thorough way.
    sent: Cell<bool>,
    /// Whether Prism was allowed when the window opened.
    allowed: Cell<bool>,
}

thread_local! {
    static OPEN: RefCell<Option<Retained<Controller>>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismWelcomeController"]
    #[ivars = State]
    struct Controller;

    impl Controller {
        #[unsafe(method(act:))]
        fn act(&self, sender: &NSControl) {
            super::crash::guarded(|| self.changed(sender));
        }
    }

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            super::crash::guarded(|| self.closing());
        }
    }
);

fn permission_about(allowed: bool, whole: bool) -> String {
    match (allowed, whole) {
        (true, _) => format!("Allowed. {APP_NAME} can capture the screen."),
        (false, true) => format!(
            "macOS asks before any app may see the screen. Turn {APP_NAME} on in System Settings, under Privacy & Security, Screen Recording. Nothing {APP_NAME} captures leaves this Mac."
        ),
        (false, false) => format!(
            "macOS asks before any app may see the screen. Turn {APP_NAME} on in System Settings, under Privacy & Security, Screen Recording. {APP_NAME} notices when you do, and takes the capture you asked for. If macOS offers to quit and reopen {APP_NAME}, let it."
        ),
    }
}

/// The app icon as a picture `points` across.
fn icon(points: u32) -> Option<Retained<objc2_app_kit::NSImage>> {
    let size = points * 2;
    let image = Image::from_bgra(size, size, prism_core::icon::render_bgra(size))?;
    super::pixels::ns_image(&image, 2.0, false)
}

impl Controller {
    fn target(&self) -> &AnyObject {
        self
    }

    fn describe(&self, tag: isize, text: &str) {
        ui::describe(&self.ivars().abouts.borrow(), tag, text);
    }

    fn changed(&self, sender: &NSControl) {
        match sender.tag() {
            OPEN_SETTINGS => {
                // The first time, this makes macOS show its own prompt and put Prism in the
                // list, switched off. The switch itself is the user's to turn on.
                capture::request_permission();
                capture::open_permission_settings();
                self.ivars().sent.set(true);
            }
            DONE => {
                if let Some(window) = self.ivars().window.borrow().clone() {
                    window.close();
                }
            }
            AUTOSTART => {
                let wanted = sender.downcast_ref::<NSSwitch>().is_some_and(|s| s.state() == NSControlStateValueOn);
                let problem = system::set_autostart(wanted).err();
                let now = system::autostart();
                if let Some(switch) = sender.downcast_ref::<NSSwitch>() {
                    switch.setState(if now == system::Autostart::On || (wanted && now == system::Autostart::NeedsApproval) { NSControlStateValueOn } else { NSControlStateValueOff });
                }
                self.describe(AUTOSTART, &problem.map_or_else(|| "It waits quietly in the menu bar.".to_string(), |why| format!("Not changed: {why}")));
            }
            _ => {}
        }
    }

    /// The shortcut's recorder heard something.
    fn heard(&self, heard: Heard) {
        let keys = match heard {
            Heard::Began => {
                app::pause_shortcuts(true);
                return self.describe(SHORTCUT, "Press the keys you want, or Esc to leave it as it was.");
            }
            Heard::Refused(why) => return self.describe(SHORTCUT, &why),
            Heard::Shortcut(keys) => keys,
            Heard::Default => hotkey::DEFAULTS[0].to_string(),
            Heard::Off => String::new(),
            Heard::Cancelled | Heard::Letter(_) => {
                app::pause_shortcuts(false);
                return self.describe(SHORTCUT, SHORTCUT_ABOUT);
            }
        };
        app::pause_shortcuts(false);
        let applied = app::update_settings(|s| s.hotkeys.region = keys.clone());
        let problem = applied.hotkey_problems.iter().find(|(slot, _)| *slot == 0).map(|(_, why)| why.clone());
        self.describe(SHORTCUT, problem.as_deref().unwrap_or(SHORTCUT_ABOUT));
        if let Some(recorder) = self.ivars().recorder.borrow().as_ref() {
            recorder.show(&keys);
        }
    }

    /// Look whether Screen Recording has been allowed since the window opened.
    fn look(&self) {
        let state = self.ivars();
        if state.allowed.get() {
            return;
        }
        let allowed = if state.sent.get() { capture::look_for_permission() } else { capture::has_permission() };
        if !allowed {
            return;
        }
        state.allowed.set(true);
        self.describe(PERMISSION, &permission_about(true, state.whole));
        if let Some(button) = state.allow.borrow().as_ref() {
            button.setHidden(true);
        }
        super::settings_win::refresh();
        if !state.whole {
            // The note has done its job: out of the way, and on with the capture.
            if let Some(window) = state.window.borrow().clone() {
                window.close();
            }
            toast::show("Screen Recording is on", &format!("{APP_NAME} can capture the screen now."), None, None, toast::Click::None);
        }
        app::permission_granted();
    }

    fn closing(&self) {
        let state = self.ivars();
        if let Some(timer) = state.watch.borrow_mut().take() {
            timer.invalidate();
        }
        app::pause_shortcuts(false);
        if state.whole {
            // Seen: it doesn't open by itself again.
            app::update_settings(|s| s.onboarded = true);
        }
        let gone = OPEN.with(|open| open.borrow_mut().take());
        util::later(move || drop(gone));
    }
}

fn build(mtm: MainThreadMarker, whole: bool) -> Retained<Controller> {
    let allowed = capture::has_permission();
    let state = State {
        window: RefCell::new(None),
        whole,
        abouts: RefCell::new(Vec::new()),
        recorder: RefCell::new(None),
        allow: RefCell::new(None),
        watch: RefCell::new(None),
        sent: Cell::new(false),
        allowed: Cell::new(allowed),
    };
    let controller: Retained<Controller> = {
        let this = Controller::alloc(mtm).set_ivars(state);
        unsafe { msg_send![super(this), init] }
    };
    let s = app::settings_snapshot().unwrap_or_else(app::mac_defaults);
    let mut page = Page::new(mtm, WIDTH);
    page.space(28.0);
    if whole {
        if let Some(picture) = icon(72) {
            let view = NSImageView::imageViewWithImage(&picture, mtm);
            view.setFrame(rect(ui::MARGIN + 12.0, 28.0, 72.0, 72.0));
            page.view.addSubview(&view);
            page.space(84.0);
        }
        page.heading(&format!("Welcome to {APP_NAME}"));
        page.space(-6.0);
        page.note("Capture the screen, mark it up right where you took it, and copy or save it with one key.");
        page.space(16.0);
        let this = controller.retain();
        let recorder = RecorderButton::new(mtm, Listens::Shortcut, 0, 140.0, move |_, heard| this.heard(heard));
        recorder.show(&s.hotkeys.region);
        page.group(
            "Your shortcut",
            vec![Row::new("Capture a region", SHORTCUT_ABOUT).with(&recorder).tagged(SHORTCUT, "Add \u{2318} or \u{2303}, so that typing still works. And a little more room for a longer note.".to_string())],
        );
        *controller.ivars().recorder.borrow_mut() = Some(recorder);
    } else {
        page.heading(&format!("{APP_NAME} needs your permission"));
        page.space(4.0);
    }

    let mut permission = Row::new("Screen Recording", &permission_about(allowed, whole)).tagged(PERMISSION, permission_about(allowed, whole));
    if !allowed {
        let allow = ui::button(mtm, "Open System Settings\u{2026}", controller.target(), sel!(act:), OPEN_SETTINGS);
        permission = permission.with(&allow);
        *controller.ivars().allow.borrow_mut() = Some(allow);
    }
    page.group(if whole { "Permission" } else { "" }, vec![permission]);

    if !whole {
        page.space(-10.0);
        page.note(ALREADY_ON);
        page.space(10.0);
    }

    if whole && system::autostart() != system::Autostart::Unavailable {
        let switch = NSSwitch::initWithFrame(NSSwitch::alloc(mtm), rect(0.0, 0.0, 40.0, 22.0));
        switch.setControlSize(objc2_app_kit::NSControlSize::Small);
        switch.sizeToFit();
        switch.setState(if system::autostart() == system::Autostart::On { NSControlStateValueOn } else { NSControlStateValueOff });
        switch.setTag(AUTOSTART);
        unsafe {
            switch.setTarget(Some(controller.target()));
            switch.setAction(Some(sel!(act:)));
        }
        page.group("", vec![Row::new(&format!("Start {APP_NAME} when I sign in"), "It waits quietly in the menu bar.").with(&switch).tagged(AUTOSTART, "Not changed: and whatever reason macOS gives for it.".to_string())]);
    }
    if whole {
        page.space(-10.0);
        page.note(&format!("{APP_NAME} lives in the menu bar, at the top right of the screen. The other shortcuts and everything else are in Settings, from its menu."));
        page.space(10.0);
    }

    // The one button, at the bottom right, which Return presses.
    let done = ui::button(mtm, if whole { "Get Started" } else { "Not Now" }, controller.target(), sel!(act:), DONE);
    done.setKeyEquivalent(&ns("\r"));
    let size = done.frame().size;
    let width = size.width.max(96.0);
    page.space(2.0);
    let (view, abouts) = {
        let at = rect(WIDTH - ui::MARGIN - width, 0.0, width, size.height);
        let holder = ui::flipped(mtm, at);
        done.setFrame(rect(0.0, 0.0, width, size.height));
        holder.addSubview(&done);
        // Placed by hand under everything else.
        let (view, abouts) = page.finish();
        let bottom = view.frame().size.height;
        holder.setFrameOrigin(objc2_core_foundation::CGPoint { x: WIDTH - ui::MARGIN - width, y: bottom });
        view.addSubview(&holder);
        view.setFrameSize(objc2_core_foundation::CGSize { width: WIDTH, height: bottom + size.height + 22.0 });
        (view, abouts)
    };
    *controller.ivars().abouts.borrow_mut() = abouts;

    let height = view.frame().size.height;
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::FullSizeContentView;
    let window = unsafe { NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), rect(0.0, 0.0, WIDTH, height), style, NSBackingStoreType::Buffered, false) };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&ns(&if whole { format!("Welcome to {APP_NAME}") } else { format!("{APP_NAME} and Screen Recording") }));
    window.setTitlebarAppearsTransparent(true);
    window.setTitleVisibility(objc2_app_kit::NSWindowTitleVisibility::Hidden);
    window.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
    window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    window.setContentView(Some(&view));
    window.center();
    *controller.ivars().window.borrow_mut() = Some(window);

    if !allowed {
        // Looked at every couple of seconds, and only while this window is up and waiting.
        let watcher = objc2::rc::Weak::from_retained(&controller);
        let fire = block2::RcBlock::new(move |_timer: std::ptr::NonNull<NSTimer>| {
            if let Some(controller) = watcher.load() {
                super::crash::guarded(|| controller.look());
            }
        });
        let timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(2.0, true, &fire) };
        *controller.ivars().watch.borrow_mut() = Some(timer);
    }
    controller
}

fn show(whole: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // One at a time. The whole welcome takes the note's place, since it says the same and more.
    let existing = OPEN.with(|open| open.borrow().clone());
    let controller = match existing {
        Some(open) if open.ivars().whole || !whole => open,
        Some(open) => {
            if let Some(window) = open.ivars().window.borrow().clone() {
                window.close();
            }
            let made = build(mtm, whole);
            OPEN.with(|slot| *slot.borrow_mut() = Some(made.clone()));
            made
        }
        None => {
            let made = build(mtm, whole);
            OPEN.with(|slot| *slot.borrow_mut() = Some(made.clone()));
            made
        }
    };
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    if let Some(window) = controller.ivars().window.borrow().as_ref() {
        window.makeKeyAndOrderFront(None);
    }
}

/// The welcome: on first start, and with `--welcome`.
pub fn open() {
    show(true);
}

/// The note that Prism isn't allowed to record the screen yet, and how to allow it.
pub fn open_permission() {
    show(false);
}

/// The window's number, for checking what it shows.
pub fn window_number() -> Option<u32> {
    OPEN.with(|open| open.borrow().as_ref().and_then(|c| c.ivars().window.borrow().as_ref().map(|w| w.windowNumber() as u32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_permission_note_says_where_to_allow_it() {
        for whole in [true, false] {
            let says = permission_about(false, whole);
            assert!(says.contains("Privacy & Security") && says.contains("Screen Recording"));
        }
        assert!(permission_about(true, true).starts_with("Allowed"));
        assert!(ALREADY_ON.contains("minus button") && ALREADY_ON.contains("Open System Settings"), "and what to do if it's on and doesn't count");
    }

    #[test]
    fn the_icon_is_the_apps_own() {
        let size = 144;
        let drawn = prism_core::icon::render_bgra(size);
        assert_eq!(drawn.len(), (size * size * 4) as usize);
        // Opaque in the middle of the tile, clear in the corner outside its rounded shape.
        assert_eq!(drawn[((size / 2 * size + size / 6) * 4 + 3) as usize], 255);
        assert_eq!(drawn[3], 0);
    }
}
