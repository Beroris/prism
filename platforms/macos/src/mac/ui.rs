//! The pieces Settings and the welcome are built from: labels in Geist, grouped rows the way
//! System Settings lays them out, and the button that records a shortcut.
//!
//! Everything here is a real AppKit control or a plain label, so light and dark, the accent
//! colour, keyboard access and VoiceOver come from the system. Positions are worked out here,
//! top down, since a settings page is a fixed list.

use super::hotkey;
use super::text::ui_font;
use super::util::ns;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezelStyle, NSBox, NSBoxType, NSButton, NSColor, NSControl, NSEvent, NSEventModifierFlags, NSLineBreakMode, NSTextField, NSTitlePosition, NSView,
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSObjectProtocol, NSRect};
use std::cell::{Cell, RefCell};

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
}

define_class!(
    // A plain view whose top-left corner is (0, 0), so a page can be laid out from the top down.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismFlippedView"]
    pub struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }

    unsafe impl NSObjectProtocol for FlippedView {}
);

pub fn flipped(mtm: MainThreadMarker, frame: NSRect) -> Retained<FlippedView> {
    unsafe { msg_send![FlippedView::alloc(mtm), initWithFrame: frame] }
}

/// A line of text in Geist that takes no clicks.
pub fn label(mtm: MainThreadMarker, text: &str, size: f64, weight: u32, color: &NSColor) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&ns(text), mtm);
    label.setFont(Some(&ui_font(size, weight)));
    label.setTextColor(Some(color));
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.sizeToFit();
    label
}

/// Text in Geist that wraps to `width`. Returns it with the height it needs.
pub fn wrapping(mtm: MainThreadMarker, text: &str, size: f64, weight: u32, color: &NSColor, width: f64) -> (Retained<NSTextField>, f64) {
    let label = NSTextField::wrappingLabelWithString(&ns(text), mtm);
    label.setFont(Some(&ui_font(size, weight)));
    label.setTextColor(Some(color));
    label.setSelectable(false);
    let height = wrapped_height(&label, width);
    (label, height)
}

/// How high `label` is when its text is wrapped to `width`.
pub fn wrapped_height(label: &NSTextField, width: f64) -> f64 {
    label.setPreferredMaxLayoutWidth(width);
    label.sizeThatFits(CGSize { width, height: 10_000.0 }).height.ceil()
}

/// Set a control's text in Geist, at the size controls use.
pub fn geist(control: &NSControl) {
    control.setFont(Some(&ui_font(13.0, 400)));
}

/// A push button in Geist.
pub fn button(mtm: MainThreadMarker, title: &str, target: &AnyObject, action: objc2::runtime::Sel, tag: isize) -> Retained<NSButton> {
    let button = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm) };
    geist(&button);
    button.setTag(tag);
    button.sizeToFit();
    button
}

// The page's measurements, in points.
/// Space either side of a page's groups.
pub const MARGIN: f64 = 24.0;
/// Space inside a group, either side of its rows.
const INSET: f64 = 14.0;
const ROW_PAD: f64 = 11.0;
const TITLE_PT: f64 = 13.0;
const ABOUT_PT: f64 = 11.5;

/// One row of a group: what it's called, a line or two about it, and its control.
pub struct Row {
    pub title: String,
    pub about: String,
    /// The longest text `about` may be changed to later, so the row is made high enough for
    /// it and keeps its height as the choice changes.
    pub longest_about: Option<String>,
    /// The control, at the row's right edge.
    pub control: Option<Retained<NSView>>,
    /// Controls that take the row's whole width, under its text: a text box and its buttons.
    pub below: Vec<Retained<NSView>>,
    /// Which control's choice `about` describes, to find the label again by.
    pub tag: isize,
}

impl Row {
    pub fn new(title: &str, about: &str) -> Row {
        Row { title: title.to_string(), about: about.to_string(), longest_about: None, control: None, below: Vec::new(), tag: 0 }
    }

    pub fn with(mut self, control: &NSView) -> Row {
        self.control = Some(control.retain());
        self
    }

    pub fn tagged(mut self, tag: isize, longest: String) -> Row {
        self.tag = tag;
        self.longest_about = Some(longest);
        self
    }

    pub fn under(mut self, controls: &[&NSView]) -> Row {
        self.below = controls.iter().map(|c| c.retain()).collect();
        self
    }
}

use objc2::Message;

/// The text of a row whose second line can change: its title and that line, kept in the middle
/// of the row whichever is showing.
pub struct About {
    tag: isize,
    title: Retained<NSTextField>,
    label: Retained<NSTextField>,
    /// Where the row's text goes, high enough for the longest it can be.
    room: NSRect,
}

impl About {
    fn set(&self, text: &str) {
        self.label.setStringValue(&ns(text));
        let (x, width) = (self.room.origin.x, self.room.size.width);
        let title_h = self.title.frame().size.height;
        let label_h = if text.is_empty() { 0.0 } else { 2.0 + wrapped_height(&self.label, width) };
        let top = self.room.origin.y + ((self.room.size.height - title_h - label_h) / 2.0).max(0.0).floor();
        self.title.setFrame(rect(x, top, width, title_h));
        self.label.setFrame(rect(x, top + title_h + 2.0, width, (label_h - 2.0).max(0.0)));
    }
}

/// Change what the rows with this tag say about themselves.
pub fn describe(abouts: &[About], tag: isize, text: &str) {
    abouts.iter().filter(|about| about.tag == tag).for_each(|about| about.set(text));
}

/// A page being laid out from the top down.
pub struct Page {
    pub mtm: MainThreadMarker,
    pub view: Retained<FlippedView>,
    width: f64,
    y: f64,
    /// The rows that were given a tag, to change their text by.
    pub abouts: Vec<About>,
}

impl Page {
    pub fn new(mtm: MainThreadMarker, width: f64) -> Page {
        Page { mtm, view: flipped(mtm, rect(0.0, 0.0, width, 10.0)), width, y: 0.0, abouts: Vec::new() }
    }

    pub fn space(&mut self, points: f64) {
        self.y += points;
    }

    fn add(&self, view: &NSView, frame: NSRect) {
        view.setFrame(frame);
        self.view.addSubview(view);
    }

    /// The page's name, large, at its top.
    pub fn heading(&mut self, text: &str) {
        let heading = label(self.mtm, text, 20.0, 600, &NSColor::labelColor());
        let h = heading.frame().size.height;
        self.add(&heading, rect(MARGIN + INSET, self.y, self.width - 2.0 * MARGIN - INSET, h));
        self.y += h + 14.0;
    }

    /// A line of smaller text across the page: a note under a group.
    pub fn note(&mut self, text: &str) -> Retained<NSTextField> {
        let width = self.width - 2.0 * MARGIN - 2.0 * INSET;
        let (note, h) = wrapping(self.mtm, text, ABOUT_PT, 400, &NSColor::secondaryLabelColor(), width);
        self.add(&note, rect(MARGIN + INSET, self.y, width, h));
        self.y += h + 6.0;
        note
    }

    /// A group of rows on one rounded panel, with its name above it.
    pub fn group(&mut self, name: &str, rows: Vec<Row>) {
        if !name.is_empty() {
            let name = label(self.mtm, name, 12.5, 600, &NSColor::secondaryLabelColor());
            let h = name.frame().size.height;
            self.add(&name, rect(MARGIN + INSET, self.y, self.width - 2.0 * MARGIN, h));
            self.y += h + 7.0;
        }
        let (left, width) = (MARGIN, self.width - 2.0 * MARGIN);
        // The panel goes in first, so the rows sit on top of it. It's sized once they're in.
        let panel = NSBox::initWithFrame(NSBox::alloc(self.mtm), rect(left, self.y, width, 10.0));
        panel.setBoxType(NSBoxType::Custom);
        panel.setTitlePosition(NSTitlePosition::NoTitle);
        panel.setCornerRadius(10.0);
        panel.setBorderWidth(0.5);
        panel.setBorderColor(&NSColor::separatorColor());
        panel.setFillColor(&NSColor::quaternarySystemFillColor());
        self.view.addSubview(&panel);
        let top = self.y;
        let count = rows.len();
        for (i, row) in rows.into_iter().enumerate() {
            self.row(left, width, row);
            if i + 1 < count {
                let line = NSBox::initWithFrame(NSBox::alloc(self.mtm), rect(left + INSET, self.y, width - 2.0 * INSET, 1.0));
                line.setBoxType(NSBoxType::Separator);
                self.view.addSubview(&line);
                self.y += 1.0;
            }
        }
        panel.setFrame(rect(left, top, width, self.y - top));
        self.y += 22.0;
    }

    fn row(&mut self, left: f64, width: f64, row: Row) {
        let control_size = row.control.as_ref().map(|c| c.frame().size).unwrap_or(CGSize { width: 0.0, height: 0.0 });
        let text_w = width - 2.0 * INSET - if control_size.width > 0.0 { control_size.width + 16.0 } else { 0.0 };
        let title = label(self.mtm, &row.title, TITLE_PT, 500, &NSColor::labelColor());
        let title_h = title.frame().size.height;
        let about = (!row.about.is_empty() || row.longest_about.is_some()).then(|| wrapping(self.mtm, &row.about, ABOUT_PT, 400, &NSColor::secondaryLabelColor(), text_w));
        // High enough for the longest thing this row will ever say.
        let about_h = about.as_ref().map_or(0.0, |(label, h)| match &row.longest_about {
            Some(longest) => {
                label.setStringValue(&ns(longest));
                let most = wrapped_height(label, text_w).max(*h);
                label.setStringValue(&ns(&row.about));
                most
            }
            None => *h,
        });
        let text_h = title_h + if about.is_some() { 2.0 + about_h } else { 0.0 };
        let height = (text_h.max(control_size.height) + 2.0 * ROW_PAD).ceil();
        let text_top = self.y + ((height - text_h) / 2.0).floor();
        self.add(&title, rect(left + INSET, text_top, text_w, title_h));
        if let Some((about, _)) = about {
            self.add(&about, rect(left + INSET, text_top + title_h + 2.0, text_w, about_h));
            if let Some(control) = &row.control {
                // What VoiceOver says the control is, and what it's for.
                if let Some(control) = control.downcast_ref::<NSControl>() {
                    control.setAccessibilityHelp(Some(&ns(&row.about)));
                }
            }
            if row.longest_about.is_some() {
                let about = About { tag: row.tag, title: title.clone(), label: about, room: rect(left + INSET, text_top, text_w, text_h) };
                about.set(&row.about);
                self.abouts.push(about);
            }
        }
        if let Some(control) = &row.control {
            if let Some(control) = control.downcast_ref::<NSControl>() {
                control.setAccessibilityLabel(Some(&ns(&row.title)));
            }
            self.add(control, rect(left + width - INSET - control_size.width, self.y + ((height - control_size.height) / 2.0).floor(), control_size.width, control_size.height));
        }
        self.y += height;
        if !row.below.is_empty() {
            // Left to right, the first one taking whatever width the others leave.
            let fixed: f64 = row.below.iter().skip(1).map(|c| c.frame().size.width + 8.0).sum();
            let mut x = left + INSET;
            let tallest = row.below.iter().map(|c| c.frame().size.height).fold(0.0, f64::max);
            for (i, control) in row.below.iter().enumerate() {
                let size = control.frame().size;
                let w = if i == 0 { width - 2.0 * INSET - fixed } else { size.width };
                if let (0, Some(control)) = (i, control.downcast_ref::<NSControl>()) {
                    control.setAccessibilityLabel(Some(&ns(&row.title)));
                }
                self.add(control, rect(x, self.y - 3.0 + ((tallest - size.height) / 2.0).floor(), w, size.height));
                x += w + 8.0;
            }
            self.y += tallest + ROW_PAD;
        }
    }

    /// The finished page, sized to what was put on it.
    pub fn finish(mut self) -> (Retained<FlippedView>, Vec<About>) {
        self.y += 4.0;
        self.view.setFrameSize(CGSize { width: self.width, height: self.y });
        (self.view, self.abouts)
    }
}

// --- The shortcut recorder ------------------------------------------------------------------------

/// What a recorder listens for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listens {
    /// A system-wide shortcut: a key with Command or Control.
    Shortcut,
    /// One letter, for picking a tool.
    Letter,
}

/// What came of listening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Listening has begun.
    Began,
    /// Esc, or the button lost the keyboard: leave it as it was.
    Cancelled,
    /// A shortcut, as the settings file writes it.
    Shortcut(String),
    Letter(char),
    /// Backspace: put back the default.
    Default,
    /// Forward delete: no shortcut at all.
    Off,
    /// Keys that can't be used, and why. Still listening.
    Refused(String),
}

/// Who a recorder tells: which shortcut or tool it's for, and what it heard.
type Listener = Box<dyn Fn(usize, Heard)>;

pub struct Recorder {
    listens: Listens,
    /// Which shortcut or tool this is for.
    pub slot: usize,
    listening: Cell<bool>,
    /// What it shows when it isn't listening.
    shown: RefCell<String>,
    heard: RefCell<Option<Listener>>,
}

define_class!(
    // A button that, once clicked, takes the next key press as a shortcut. It's a real button,
    // so it can be reached with Tab and pressed with Space, and VoiceOver reads it as one.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismRecorderButton"]
    #[ivars = Recorder]
    pub struct RecorderButton;

    impl RecorderButton {
        #[unsafe(method(toggle:))]
        fn toggle(&self, _sender: Option<&AnyObject>) {
            if self.ivars().listening.get() {
                self.stop();
                self.tell(Heard::Cancelled);
            } else {
                self.start();
            }
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // Tabbed or clicked away from while listening: leave things as they were.
        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            if self.ivars().listening.get() {
                self.stop();
                self.tell(Heard::Cancelled);
            }
            unsafe { msg_send![super(self), resignFirstResponder] }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.key(event) {
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
        }

        // Keys with Command come this way, before the menus get them: while listening, Command-H
        // is a shortcut being recorded, not a reason to hide.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            self.ivars().listening.get() && self.key(event)
        }
    }

    unsafe impl NSObjectProtocol for RecorderButton {}
);

impl RecorderButton {
    pub fn new(mtm: MainThreadMarker, listens: Listens, slot: usize, width: f64, heard: impl Fn(usize, Heard) + 'static) -> Retained<RecorderButton> {
        let ivars = Recorder { listens, slot, listening: Cell::new(false), shown: RefCell::new(String::new()), heard: RefCell::new(Some(Box::new(heard))) };
        let this = RecorderButton::alloc(mtm).set_ivars(ivars);
        let this: Retained<RecorderButton> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, width, 28.0)] };
        this.setBezelStyle(NSBezelStyle::Push);
        unsafe {
            let target: &AnyObject = &this;
            this.setTarget(Some(target));
            this.setAction(Some(sel!(toggle:)));
        }
        this.setFont(Some(&ui_font(13.0, 500)));
        this.sizeToFit();
        let height = this.frame().size.height;
        this.setFrameSize(CGSize { width, height });
        this
    }

    /// Show a shortcut (as the settings file writes it), or a tool's letter.
    pub fn show(&self, value: &str) {
        let shown = match self.ivars().listens {
            Listens::Shortcut if value.trim().is_empty() => "Off".to_string(),
            Listens::Shortcut => hotkey::pretty(value),
            Listens::Letter => value.to_string(),
        };
        let said = match self.ivars().listens {
            Listens::Shortcut if value.trim().is_empty() => "no shortcut".to_string(),
            Listens::Shortcut => hotkey::spoken(value),
            Listens::Letter => value.to_string(),
        };
        self.setAccessibilityValueDescription(Some(&ns(&said)));
        *self.ivars().shown.borrow_mut() = shown;
        if !self.ivars().listening.get() {
            self.setTitle(&ns(&self.ivars().shown.borrow()));
        }
    }

    pub fn is_listening(&self) -> bool {
        self.ivars().listening.get()
    }

    fn tell(&self, heard: Heard) {
        // Taken out while it runs: what it does may rebuild the page this button is on.
        let Some(callback) = self.ivars().heard.borrow_mut().take() else { return };
        let _alive = self.retain();
        super::crash::guarded(|| callback(self.ivars().slot, heard));
        let mut slot = self.ivars().heard.borrow_mut();
        if slot.is_none() {
            *slot = Some(callback);
        }
    }

    fn start(&self) {
        self.ivars().listening.set(true);
        self.setTitle(&ns(match self.ivars().listens {
            Listens::Shortcut => "Press keys\u{2026}",
            Listens::Letter => "\u{2026}",
        }));
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(self));
        }
        self.tell(Heard::Began);
    }

    /// Stop listening and show what's set.
    pub fn stop(&self) {
        self.ivars().listening.set(false);
        self.setTitle(&ns(&self.ivars().shown.borrow()));
    }

    /// A key was pressed. Returns whether it was taken.
    fn key(&self, event: &NSEvent) -> bool {
        if !self.ivars().listening.get() {
            return false;
        }
        let (code, flags) = (event.keyCode(), event.modifierFlags());
        let held = hotkey::Held {
            ctrl: flags.contains(NSEventModifierFlags::Control),
            alt: flags.contains(NSEventModifierFlags::Option),
            shift: flags.contains(NSEventModifierFlags::Shift),
            cmd: flags.contains(NSEventModifierFlags::Command),
        };
        let bare = !(held.ctrl || held.alt || held.cmd);
        let typed = event.charactersIgnoringModifiers().map(|text| text.to_string()).unwrap_or_default();
        if hotkey::closes_window(held, &typed) {
            // Left as it was, and the menu closes the window.
            self.stop();
            self.tell(Heard::Cancelled);
            return false;
        }
        let heard = match (self.ivars().listens, code) {
            // Esc.
            (_, 53) if bare => Heard::Cancelled,
            // Backspace, and forward delete.
            (_, 51) if bare && !held.shift => Heard::Default,
            (Listens::Shortcut, 117) if bare && !held.shift => Heard::Off,
            // Tab moves on, as it does everywhere.
            (_, 48) if bare => return false,
            (Listens::Shortcut, code) => match hotkey::recorded(held, code) {
                Ok(keys) => Heard::Shortcut(keys),
                Err(why) => Heard::Refused(why),
            },
            (Listens::Letter, _) if !bare => Heard::Refused("Just the letter, without \u{2318}, \u{2303} or \u{2325}.".to_string()),
            (Listens::Letter, _) => {
                let typed = typed.to_uppercase();
                let mut chars = typed.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if c.is_ascii_uppercase() => Heard::Letter(c),
                    _ => Heard::Refused("Tools take a letter from A to Z. Try another.".to_string()),
                }
            }
        };
        if !matches!(heard, Heard::Refused(_)) {
            self.stop();
        }
        self.tell(heard);
        true
    }
}
