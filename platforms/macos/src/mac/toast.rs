//! A small card in the corner after copying or saving: thumbnail, what happened, and a click
//! target. It's a panel of Prism's own rather than a system notification, so it appears
//! instantly, never piles up in Notification Centre, needs no permission and goes away by
//! itself. It never takes the keyboard, or brings Prism in front of the app being used.

use super::capture;
use super::text::ui_font;
use super::util::ns;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAnimationContext, NSBackingStoreType, NSColor, NSCursor, NSEvent, NSImageScaling, NSImageView, NSLineBreakMode,
    NSPanel, NSScreen, NSStatusWindowLevel, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSNumber, NSObjectProtocol, NSRect, NSString, NSTimer};
use prism_core::settings::PopupPosition;
use prism_core::{IRect, Image};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

#[derive(Clone)]
pub enum Click {
    None,
    /// Show the file in Finder.
    Reveal(PathBuf),
    /// Open with the default app.
    Open(PathBuf),
    /// Ask where to save a capture that couldn't be saved where it was meant to go. The popup
    /// holds the capture itself, so it lasts exactly as long as the offer does.
    SaveElsewhere(std::rc::Rc<Image>, Option<IRect>),
}

impl Click {
    /// What a click does, in a few words, for VoiceOver. `None` when it does nothing.
    fn says(&self) -> Option<&'static str> {
        match self {
            Click::None => None,
            Click::Reveal(_) => Some("Show in Finder"),
            Click::Open(_) => Some("Open"),
            Click::SaveElsewhere(..) => Some("Choose where to save"),
        }
    }
}

/// How long a popup stays when not pointed at, unless it's given longer.
pub const LIFE_MS: u32 = 3200;
/// For a popup that needs an answer, such as a capture that couldn't be saved.
pub const ATTENTION_MS: u32 = 20_000;

// Sizes, in points.
const CARD_W: f64 = 340.0;
const PAD: f64 = 12.0;
const THUMB_W: f64 = 96.0;
const THUMB_H: f64 = 58.0;
/// How far the card keeps from the edges of the screen.
const INSET: f64 = 16.0;
const FADE_SECONDS: f64 = 0.22;

struct Live {
    panel: Retained<NSPanel>,
    click: Click,
    /// How long it stays when not pointed at.
    life: u32,
    timer: Option<Retained<NSTimer>>,
}

thread_local! {
    static LIVE: RefCell<Option<Live>> = const { RefCell::new(None) };
    static POSITION: Cell<PopupPosition> = const { Cell::new(PopupPosition::BottomRight) };
}

define_class!(
    // The card's content: the whole of it is one thing to click.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismToastView"]
    struct ToastView;

    impl ToastView {
        // A click acts even though the panel never becomes the window in front.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            super::crash::guarded(clicked);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, _event: &NSEvent) {
            close();
        }

        // Pointed at, it stays.
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            hold();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            let life = LIVE.with(|live| live.borrow().as_ref().map(|l| l.life));
            if let Some(life) = life {
                start_life(life.min(LIFE_MS));
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let acts = LIVE.with(|live| live.borrow().as_ref().is_some_and(|l| l.click.says().is_some()));
            if acts {
                self.addCursorRect_cursor(self.bounds(), &NSCursor::pointingHandCursor());
            }
        }

        // What VoiceOver does with it: press it, as a click would.
        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_press(&self) -> bool {
            super::crash::guarded(clicked);
            true
        }
    }

    unsafe impl NSObjectProtocol for ToastView {}
);

/// Where toasts appear from now on.
pub fn set_position(position: PopupPosition) {
    POSITION.with(|p| p.set(position));
}

/// Where a card of `size` goes in `area`, the part of a screen not under the menu bar or the
/// Dock, keeping `inset` from the edges. In AppKit's coordinates, where y runs up.
fn place(position: PopupPosition, area: CGRect, size: (f64, f64), inset: f64) -> (f64, f64) {
    use PopupPosition::*;
    let (w, h) = size;
    let x = match position {
        BottomLeft | TopLeft => area.origin.x + inset,
        BottomCenter | TopCenter => area.origin.x + (area.size.width - w) / 2.0,
        BottomRight | TopRight => area.origin.x + area.size.width - w - inset,
    };
    let y = match position {
        TopLeft | TopCenter | TopRight => area.origin.y + area.size.height - h - inset,
        _ => area.origin.y + inset,
    };
    (x.round(), y.round())
}

/// The part of the screen to put a card on: the display that holds `near` (desktop pixels), or
/// the one the pointer is on.
fn work_area(mtm: MainThreadMarker, near: Option<IRect>) -> Option<CGRect> {
    let displays = capture::displays();
    let display = near.and_then(|r| capture::display_of(&displays, r).cloned()).or_else(capture::display_under_pointer)?;
    let screens = NSScreen::screens(mtm);
    let number = ns("NSScreenNumber");
    let on = screens
        .iter()
        .find(|screen| screen.deviceDescription().objectForKey(&number).and_then(|n| n.downcast::<NSNumber>().ok()).is_some_and(|n| n.as_u32() == display.id))
        .or_else(|| screens.firstObject())?;
    Some(on.visibleFrame())
}

fn label(mtm: MainThreadMarker, text: &str, size: f64, weight: u32, color: &NSColor, frame: NSRect) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&ns(text), mtm);
    label.setFont(Some(&ui_font(size, weight)));
    label.setTextColor(Some(color));
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.setMaximumNumberOfLines(1);
    label.setFrame(frame);
    label
}

/// Show a toast in the chosen corner of the display containing `near` (desktop pixels), or of
/// the pointer's display.
pub fn show(title: &str, body: &str, thumb: Option<&Image>, near: Option<IRect>, click: Click) {
    show_for(title, body, thumb, near, click, LIFE_MS);
}

/// [`show`], staying for `life` milliseconds when not pointed at. Says whether it went up.
pub fn show_for(title: &str, body: &str, thumb: Option<&Image>, near: Option<IRect>, click: Click, life: u32) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    close();
    let Some(area) = work_area(mtm, near) else { return false };
    let body = body.lines().next().unwrap_or("");
    let says = if body.trim().is_empty() { title.to_string() } else { format!("{title}. {body}") };
    let card_h = THUMB_H + PAD * 2.0;
    let size = CGSize { width: CARD_W, height: card_h };
    let (x, y) = place(POSITION.with(|p| p.get()), area, (CARD_W, card_h), INSET);
    let frame = NSRect { origin: CGPoint { x, y }, size };
    let whole = NSRect { origin: CGPoint { x: 0.0, y: 0.0 }, size };

    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        frame,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSStatusWindowLevel);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle);

    // The system's own frosted material, which follows light and dark by itself.
    let glass = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), whole);
    glass.setMaterial(NSVisualEffectMaterial::HUDWindow);
    glass.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    glass.setState(NSVisualEffectState::Active);
    glass.setWantsLayer(true);
    if let Some(layer) = glass.layer() {
        layer.setCornerRadius(14.0);
        layer.setMasksToBounds(true);
    }

    let view: Retained<ToastView> = unsafe { msg_send![ToastView::alloc(mtm), initWithFrame: whole] };
    let mut text_x = PAD + 2.0;
    if let Some(picture) = thumb.and_then(|img| super::pixels::ns_image(img, 2.0, true)) {
        let shown = picture.size();
        // Centred in its box, at its own shape.
        let at = NSRect { origin: CGPoint { x: PAD + (THUMB_W - shown.width) / 2.0, y: (card_h - shown.height) / 2.0 }, size: shown };
        let image = NSImageView::imageViewWithImage(&picture, mtm);
        image.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        image.setFrame(at);
        image.setWantsLayer(true);
        if let Some(layer) = image.layer() {
            layer.setCornerRadius(5.0);
            layer.setMasksToBounds(true);
            layer.setBorderWidth(0.5);
            layer.setBorderColor(Some(&NSColor::separatorColor().CGColor()));
        }
        view.addSubview(&image);
        text_x = PAD + THUMB_W + PAD;
    }
    let text_w = CARD_W - PAD - text_x;
    let (title_h, body_h, gap) = (18.0, 16.0, 2.0);
    let block = if body.is_empty() { title_h } else { title_h + gap + body_h };
    let top = (card_h + block) / 2.0;
    let title_label = label(mtm, title, 13.0, 600, &NSColor::labelColor(), NSRect { origin: CGPoint { x: text_x, y: top - title_h }, size: CGSize { width: text_w, height: title_h } });
    view.addSubview(&title_label);
    if !body.is_empty() {
        let body_label = label(mtm, body, 12.0, 400, &NSColor::secondaryLabelColor(), NSRect { origin: CGPoint { x: text_x, y: top - title_h - gap - body_h }, size: CGSize { width: text_w, height: body_h } });
        // Cut in the middle: what matters in a file's name is how it starts and how it ends.
        body_label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        view.addSubview(&body_label);
    }
    let tracking = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            whole,
            NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveAlways | NSTrackingAreaOptions::InVisibleRect,
            Some(&view),
            None,
        )
    };
    view.addTrackingArea(&tracking);
    // To VoiceOver it's one button that says what happened and what pressing it does.
    view.setAccessibilityElement(true);
    unsafe { view.setAccessibilityRole(Some(NSAccessibilityButtonRole)) };
    view.setAccessibilityLabel(Some(&ns(&says)));
    if let Some(does) = click.says() {
        view.setAccessibilityHelp(Some(&ns(does)));
    }
    glass.addSubview(&view);
    panel.setContentView(Some(&glass));
    // Never in a capture of Prism's own: the next one may be taken while this is still up.
    capture::leave_out(panel.windowNumber() as u32);

    panel.setAlphaValue(0.0);
    panel.orderFrontRegardless();
    fade(&panel, 1.0);
    announce(&says);
    LIVE.with(|live| *live.borrow_mut() = Some(Live { panel, click, life, timer: None }));
    start_life(life);
    true
}

fn fade(panel: &NSPanel, to: f64) {
    NSAnimationContext::beginGrouping();
    NSAnimationContext::currentContext().setDuration(FADE_SECONDS);
    let animator: Retained<NSPanel> = unsafe { msg_send![panel, animator] };
    animator.setAlphaValue(to);
    NSAnimationContext::endGrouping();
}

/// Read what the popup says to someone using VoiceOver.
fn announce(says: &str) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    let keys = [&*ns("AXAnnouncementKey"), &*ns("AXPriorityKey")];
    let text: Retained<AnyObject> = Retained::into_super(Retained::into_super(ns(says)));
    // 50 is the middle priority: said when what's being read now is done.
    let priority: Retained<AnyObject> = Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_i32(50))));
    let info = objc2_foundation::NSDictionary::from_retained_objects(&keys, &[text, priority]);
    unsafe {
        objc2_app_kit::NSAccessibilityPostNotificationWithUserInfo(&app, &NSString::from_str("AXAnnouncementRequested"), Some(&info));
    }
}

/// Stop the clock: the card stays while it's pointed at.
fn hold() {
    LIVE.with(|live| {
        if let Some(timer) = live.borrow_mut().as_mut().and_then(|l| l.timer.take()) {
            timer.invalidate();
        }
    });
}

/// Start the clock again: after `ms` the card fades away.
fn start_life(ms: u32) {
    hold();
    let fire = block2::RcBlock::new(move |_timer: std::ptr::NonNull<NSTimer>| {
        super::crash::guarded(fade_away);
    });
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(ms as f64 / 1000.0, false, &fire) };
    unsafe { objc2_foundation::NSRunLoop::mainRunLoop().addTimer_forMode(&timer, objc2_foundation::NSRunLoopCommonModes) };
    LIVE.with(|live| {
        if let Some(l) = live.borrow_mut().as_mut() {
            l.timer = Some(timer);
        }
    });
}

/// Fade out, then go.
fn fade_away() {
    let Some(panel) = LIVE.with(|live| live.borrow().as_ref().map(|l| l.panel.clone())) else { return };
    fade(&panel, 0.0);
    let number = panel.windowNumber();
    super::util::after(FADE_SECONDS + 0.05, move || {
        // Only if it's still the same card: another may have taken its place meanwhile.
        if LIVE.with(|live| live.borrow().as_ref().is_some_and(|l| l.panel.windowNumber() == number)) {
            close();
        }
    });
}

/// The card was clicked: do what it offered, and go.
fn clicked() {
    let Some(click) = LIVE.with(|live| live.borrow().as_ref().map(|l| l.click.clone())) else { return };
    close();
    match click {
        Click::None => {}
        Click::Reveal(path) => super::util::reveal_in_finder(&path),
        Click::Open(path) => super::util::open_path(&path),
        Click::SaveElsewhere(img, near) => super::app::save_elsewhere(img, near),
    }
}

/// Take the popup down at once, if one is up.
pub fn close() {
    let Some(mut live) = LIVE.with(|live| live.borrow_mut().take()) else { return };
    if let Some(timer) = live.timer.take() {
        timer.invalidate();
    }
    capture::stop_leaving_out(live.panel.windowNumber() as u32);
    live.panel.orderOut(None);
    // The panel is in the middle of a click when this is called from one: let it go later.
    super::util::later(move || drop(live));
}

/// The window number of the popup that's up, for checking what it shows.
pub fn window_number() -> Option<u32> {
    LIVE.with(|live| live.borrow().as_ref().map(|l| l.panel.windowNumber() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_goes_in_the_chosen_corner() {
        // A screen's usable part, 1800 by 1100 points, starting 40 up from the bottom (a Dock).
        let area = CGRect { origin: CGPoint { x: 0.0, y: 40.0 }, size: CGSize { width: 1800.0, height: 1100.0 } };
        let size = (340.0, 82.0);
        assert_eq!(place(PopupPosition::BottomRight, area, size, 16.0), (1800.0 - 340.0 - 16.0, 56.0));
        assert_eq!(place(PopupPosition::BottomLeft, area, size, 16.0), (16.0, 56.0));
        assert_eq!(place(PopupPosition::TopRight, area, size, 16.0), (1444.0, 40.0 + 1100.0 - 82.0 - 16.0));
        assert_eq!(place(PopupPosition::TopCenter, area, size, 16.0).0, 730.0);
        assert_eq!(place(PopupPosition::BottomCenter, area, size, 16.0), (730.0, 56.0));
    }

    #[test]
    fn a_click_says_what_it_does() {
        assert_eq!(Click::None.says(), None);
        assert_eq!(Click::Reveal(PathBuf::from("/tmp/a.png")).says(), Some("Show in Finder"));
    }
}
