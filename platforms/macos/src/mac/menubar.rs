//! The menu-bar item and its menu. Event driven: no timers.

use super::app::{self, Command};
use super::hotkey;
use super::util::{APP_NAME, ns};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSAccessibility, NSEventModifierFlags, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem};
use objc2_foundation::{NSObject, NSObjectProtocol};
use prism_core::Image;
use prism_core::settings::Settings;
use std::cell::RefCell;
use tiny_skia::{Color, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};

define_class!(
    // What the menu's items are sent to.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismMenuTarget"]
    struct MenuTarget;

    impl MenuTarget {
        // The captures wait a moment, so the menu has faded out before the screen is frozen.
        #[unsafe(method(captureRegion:))]
        fn capture_region(&self, _sender: Option<&AnyObject>) {
            app::run_soon(Command::Region);
        }

        #[unsafe(method(captureScreen:))]
        fn capture_screen(&self, _sender: Option<&AnyObject>) {
            app::run_soon(Command::Screen);
        }

        #[unsafe(method(copyText:))]
        fn copy_text(&self, _sender: Option<&AnyObject>) {
            app::run_soon(Command::Text);
        }

        #[unsafe(method(openFolder:))]
        fn open_folder(&self, _sender: Option<&AnyObject>) {
            super::crash::guarded(app::open_save_folder);
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            super::crash::guarded(|| app::run(Command::Settings));
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            super::crash::guarded(|| app::run(Command::Quit));
        }
    }

    unsafe impl NSObjectProtocol for MenuTarget {}
);

struct Shown {
    item: Retained<NSStatusItem>,
    target: Retained<MenuTarget>,
}

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

/// Prism's mark for the menu bar: the four sides of a selection and the point being dragged,
/// in one colour that macOS tints to suit the bar. The same numbers as the app icon's mark.
fn mark(size: u32) -> Image {
    let mut pm = Pixmap::new(size, size).expect("a small picture");
    // The mark runs from 312 to 712 in the icon's 1024 box, and its sides are 88 thick.
    let (near, far, side) = (312.0, 712.0, 88.0);
    let scale = size as f32 / (far - near + side + 40.0);
    let to_px = Transform::from_translate(-(near + far) / 2.0, -(near + far) / 2.0).post_scale(scale, scale).post_translate(size as f32 / 2.0, size as f32 / 2.0);
    let mut paint = Paint::default();
    paint.set_color(Color::BLACK);
    paint.anti_alias = true;
    let (gap, point_gap) = (80.0, 164.0);
    let mut pb = PathBuilder::new();
    for (x1, y1, x2, y2) in [(near + gap, near, far - gap, near), (near, near + gap, near, far - gap), (far, near + gap, far, far - point_gap), (near + gap, far, far - point_gap, far)] {
        pb.move_to(x1, y1);
        pb.line_to(x2, y2);
    }
    if let Some(sides) = pb.finish() {
        pm.stroke_path(&sides, &paint, &Stroke { width: side, line_cap: LineCap::Round, ..Stroke::default() }, to_px, None);
    }
    if let Some(point) = PathBuilder::from_circle(far - 26.0, far - 26.0, 76.0) {
        pm.fill_path(&point, &paint, tiny_skia::FillRule::Winding, to_px, None);
    }
    // Black either way round, so the red and blue channels need no swapping.
    Image::from_bgra(size, size, pm.take()).expect("its own size")
}

fn icon() -> Option<Retained<NSImage>> {
    // 18 points, drawn at twice that for Retina.
    let image = super::pixels::ns_image(&mark(36), 2.0, false)?;
    image.setTemplate(true);
    Some(image)
}

fn item(mtm: MainThreadMarker, target: &MenuTarget, title: &str, action: Sel, shortcut: &str) -> Retained<NSMenuItem> {
    let (key, flags) = hotkey::menu_equivalent(shortcut).unwrap_or_default();
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &ns(title), Some(action), &ns(&key)) };
    item.setKeyEquivalentModifierMask(NSEventModifierFlags(flags));
    unsafe { item.setTarget(Some(target)) };
    item
}

/// The menu: the same things the Windows tray menu offers. Everything else is in Settings.
fn menu(mtm: MainThreadMarker, target: &MenuTarget, s: &Settings) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(APP_NAME));
    // The shortcuts shown beside the captures are the system-wide ones, so they read the same
    // here as when pressed anywhere else.
    menu.addItem(&item(mtm, target, "Capture Region", sel!(captureRegion:), &s.hotkeys.region));
    menu.addItem(&item(mtm, target, "Capture Screen", sel!(captureScreen:), &s.hotkeys.screen));
    menu.addItem(&item(mtm, target, "Copy Text from Screen", sel!(copyText:), &s.hotkeys.text));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&item(mtm, target, "Open Screenshots Folder", sel!(openFolder:), ""));
    menu.addItem(&item(mtm, target, "Settings\u{2026}", sel!(openSettings:), "Cmd+,"));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&item(mtm, target, &format!("Quit {APP_NAME}"), sel!(quit:), "Cmd+Q"));
    menu
}

fn tip(s: &Settings) -> String {
    let keys = hotkey::pretty(&s.hotkeys.region);
    if keys.is_empty() { APP_NAME.to_string() } else { format!("{APP_NAME} ({keys})") }
}

/// Put Prism in the menu bar.
pub fn add(s: &Settings) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // -2 is `NSSquareStatusItemLength`: as wide as the bar is high.
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(-2.0);
    let target: Retained<MenuTarget> = unsafe { msg_send![MenuTarget::alloc(mtm), init] };
    if let Some(button) = item.button(mtm) {
        match icon() {
            Some(image) => button.setImage(Some(&image)),
            None => button.setTitle(&ns(APP_NAME)),
        }
        button.setToolTip(Some(&ns(&tip(s))));
        button.setAccessibilityLabel(Some(&ns(APP_NAME)));
    }
    item.setMenu(Some(&menu(mtm, &target, s)));
    SHOWN.with(|shown| *shown.borrow_mut() = Some(Shown { item, target }));
}

/// The shortcuts changed: show the new ones.
pub fn refresh(s: &Settings) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    SHOWN.with(|shown| {
        if let Some(shown) = shown.borrow().as_ref() {
            shown.item.setMenu(Some(&menu(mtm, &shown.target, s)));
            if let Some(button) = shown.item.button(mtm) {
                button.setToolTip(Some(&ns(&tip(s))));
            }
        }
    });
}

pub fn remove() {
    if let Some(shown) = SHOWN.with(|shown| shown.borrow_mut().take()) {
        NSStatusBar::systemStatusBar().removeStatusItem(&shown.item);
    }
}

/// The menu, if Prism is in the menu bar.
fn shown_menu() -> Option<Retained<NSMenu>> {
    let mtm = MainThreadMarker::new()?;
    SHOWN.with(|shown| shown.borrow().as_ref().and_then(|shown| shown.item.menu(mtm)))
}

/// What the menu offers, top to bottom, with "-" for a dividing line.
pub fn titles() -> Vec<String> {
    let Some(menu) = shown_menu() else { return Vec::new() };
    menu.itemArray().iter().map(|item| if item.isSeparatorItem() { "-".to_string() } else { item.title().to_string() }).collect()
}

/// Choose the menu's item at `index`, as a click on it would.
pub fn choose(index: usize) {
    if let Some(menu) = shown_menu() {
        menu.performActionForItemAtIndex(index as isize);
    }
}

/// Whether Prism is in the menu bar now.
pub fn is_shown() -> bool {
    SHOWN.with(|shown| shown.borrow().as_ref().is_some_and(|shown| shown.item.isVisible()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_is_drawn_in_one_colour() {
        let img = mark(36);
        let inked = img.data.chunks_exact(4).filter(|p| p[3] > 128).count();
        assert!(inked > 150 && inked < 36 * 36 / 2, "{inked}");
        // Black wherever there's anything: macOS supplies the colour.
        assert!(img.data.chunks_exact(4).all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0));
        // The corners are clear, and the dragged point fills the bottom right of the mark.
        assert_eq!(img.data[3], 0);
        let at = |x: usize, y: usize| img.data[(y * 36 + x) * 4 + 3];
        assert!(at(27, 27) > 200 && at(8, 8) < 40);
    }

    #[test]
    fn the_tooltip_names_the_shortcut() {
        let mut s = app::mac_defaults();
        assert_eq!(tip(&s), "Prism (\u{21E7}\u{2318}2)");
        s.hotkeys.region.clear();
        assert_eq!(tip(&s), "Prism");
    }
}
