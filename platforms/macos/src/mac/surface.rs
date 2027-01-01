//! The surface the capture overlay is drawn on: one borderless window covering one display,
//! above everything including the menu bar and the Dock.
//!
//! It knows nothing of the overlay. It shows a buffer of pixels one for one in device pixels,
//! says what the pointer and the keyboard do, and can be see-through. `overlay.rs` puts
//! `prism_overlay` on top of it, and `--surface-demo` (see `dev.rs`) shows it on its own.
//!
//! # Pixels
//!
//! The buffer handed to [`Surface::present`] is BGRA, 8 bits, premultiplied, top-down and the
//! size of the display in device pixels: what `prism_core::Image` holds. It's taken to be sRGB,
//! which is what captures are asked for in, so colours come out on the display as they went in.
//!
//! Showing it is two `IOSurface`s that take turns being the layer's contents. A frame copies the
//! changed rectangle into the one that isn't showing and swaps them, so a small change costs a
//! small copy, the window server never sees a frame half written, and the pixels go to the GPU
//! without being copied again.
//!
//! # Input
//!
//! Everything is reported in the surface's own device pixels, from its top-left corner. A key
//! arrives as [`Event::KeyDown`]; what it types arrives as [`Event::Text`]. With
//! [`Surface::set_text_input`] on, typing goes through the system's input methods, so dead keys
//! and composed scripts work, and a key the input method uses up isn't reported as a key at all.

use super::capture::{self, Display};
use super::crash;
use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Sel};
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSCursor, NSCursorFrameResizeDirections, NSCursorFrameResizePosition, NSEvent, NSEventModifierFlags,
    NSScreen, NSScreenSaverWindowLevel, NSTextInputClient, NSTrackingArea, NSTrackingAreaOptions, NSView, NSViewLayerContentsRedrawPolicy, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSArray, NSAttributedString, NSAttributedStringKey, NSDictionary, NSNumber, NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSUInteger};
use objc2_io_surface::{IOSurface, IOSurfaceLockOptions, IOSurfacePropertyKey, IOSurfacePropertyKeyBytesPerElement, IOSurfacePropertyKeyHeight, IOSurfacePropertyKeyPixelFormat, IOSurfacePropertyKeyWidth};
use objc2_quartz_core::kCAFilterNearest;
use prism_core::IRect;
use prism_overlay::damage::gather;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// The keys held down along with a key press or a click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    /// Option.
    pub alt: bool,
    pub cmd: bool,
}

/// A key, as far as keys are told apart here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Return,
    Tab,
    Space,
    /// The one above Return, which deletes backwards.
    Backspace,
    /// Forward delete.
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    /// F1 to F20.
    F(u8),
    /// A letter or digit key, as its capital: what the key types on the keyboard layout in
    /// use, or with Command held, what Command shortcuts take it for.
    Char(char),
    /// Any other key, by its key code.
    Other(u16),
}

/// The pointer's shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    Arrow,
    Cross,
    /// The pointing hand, over something to click.
    Hand,
    /// The I-beam.
    Text,
    /// The open hand, over something to drag about.
    Move,
    /// Resizing: up and down, left and right, and the two diagonals.
    ResizeNS,
    ResizeWE,
    ResizeNWSE,
    ResizeNESW,
}

/// What happens on a surface. Positions are in its device pixels, from its top-left corner.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The pointer moved, with or without a button held. During a drag that began here it's
    /// reported even outside the surface.
    PointerMove { x: i32, y: i32 },
    /// The pointer left for another display.
    PointerLeft,
    LeftDown { x: i32, y: i32, mods: Mods },
    LeftUp { x: i32, y: i32, mods: Mods },
    /// The second press of a double-click, in place of its `LeftDown`. Its `LeftUp` follows.
    DoubleClick { x: i32, y: i32, mods: Mods },
    RightDown { x: i32, y: i32, mods: Mods },
    RightUp { x: i32, y: i32, mods: Mods },
    /// The wheel, or two fingers on a trackpad. `dy` is positive for the wheel turned away from
    /// the user, whatever "natural scrolling" is set to. A wheel reports whole notches. A
    /// trackpad (`precise`) reports a stream of small distances in points.
    Scroll { x: i32, y: i32, dy: f32, precise: bool },
    KeyDown { key: Key, mods: Mods, repeat: bool },
    KeyUp { key: Key, mods: Mods },
    /// Shift, Control, Option or Command went down or came up.
    ModsChanged(Mods),
    /// Text was typed.
    Text(String),
    /// The paint asked for with [`Surface::request_paint`] is due: compose what changed and
    /// [`Surface::present`] it. Asked for many times before a frame, it comes once.
    Paint,
    /// The frame asked for with [`Surface::request_frame`].
    Frame,
    /// A timer started with [`Surface::start_timer`] came round.
    Timer(u32),
}

/// How a surface is opened.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Per-pixel alpha: the desktop shows through wherever the buffer isn't opaque.
    pub see_through: bool,
    /// Leave the window out of screen captures, Prism's own included.
    pub kept_out_of_captures: bool,
}

/// What a surface tells of everything that happens on it.
type Handler = Box<dyn FnMut(Event)>;

struct State {
    /// What's told about everything that happens. Taken out while it runs, so that an event
    /// arriving from inside it (a dialog's own run loop, say) finds nothing and is dropped.
    handler: RefCell<Option<Handler>>,
    size: (u32, u32),
    scale: f64,
    /// The two buffers that take turns on the screen, and which one is showing.
    buffers: [Retained<IOSurface>; 2],
    showing: Cell<usize>,
    /// For each buffer, the part of the picture it hasn't been given yet.
    behind: [RefCell<Vec<IRect>>; 2],
    /// Asked to be painted, and not yet handed out as an [`Event::Paint`].
    paint_wanted: Cell<bool>,
    cursor: Cell<Cursor>,
    timers: RefCell<HashMap<u32, Retained<NSTimer>>>,
    frame_timer: RefCell<Option<Retained<NSTimer>>>,
    /// Whether typing goes through the input system.
    text_input: Cell<bool>,
    /// An input method is part-way through composing something.
    composing: Cell<bool>,
    closed: Cell<bool>,
}

define_class!(
    // A borderless window can't take the keyboard unless it says it can.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismSurfaceWindow"]
    struct SurfaceWindow;

    impl SurfaceWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            true
        }

        // Where it's put is where it stays: over the menu bar too.
        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain(&self, frame: NSRect, _screen: Option<&NSScreen>) -> NSRect {
            frame
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismSurfaceView"]
    #[ivars = State]
    struct SurfaceView;

    impl SurfaceView {
        // The top-left corner is (0, 0), as in the buffer.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // The click that brings the window forward counts as a click.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        // The layer's contents are set by hand: AppKit keeps no backing store for it.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            if self.ivars().paint_wanted.take() {
                self.emit(Event::Paint);
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let (x, y) = self.position(event);
            self.emit(Event::PointerMove { x, y });
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let (x, y) = self.position(event);
            self.emit(Event::PointerMove { x, y });
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            let (x, y) = self.position(event);
            self.emit(Event::PointerMove { x, y });
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            let (x, y) = self.position(event);
            self.emit(Event::PointerMove { x, y });
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.emit(Event::PointerLeft);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let ((x, y), mods) = (self.position(event), mods_of(event.modifierFlags()));
            // Every second press of a run of clicks is a double-click's.
            let double = event.clickCount() >= 2 && event.clickCount() % 2 == 0;
            self.emit(if double { Event::DoubleClick { x, y, mods } } else { Event::LeftDown { x, y, mods } });
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let ((x, y), mods) = (self.position(event), mods_of(event.modifierFlags()));
            self.emit(Event::LeftUp { x, y, mods });
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            let ((x, y), mods) = (self.position(event), mods_of(event.modifierFlags()));
            self.emit(Event::RightDown { x, y, mods });
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            let ((x, y), mods) = (self.position(event), mods_of(event.modifierFlags()));
            self.emit(Event::RightUp { x, y, mods });
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let (x, y) = self.position(event);
            // "Natural" scrolling turns the wheel's direction round. Turned back here: the wheel
            // away from the user is up, however the system is set.
            let turned = if event.isDirectionInvertedFromDevice() { -1.0 } else { 1.0 };
            let dy = event.scrollingDeltaY() * turned;
            if dy != 0.0 {
                self.emit(Event::Scroll { x, y, dy: dy as f32, precise: event.hasPreciseScrollingDeltas() });
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.on_key_down(event);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            self.emit(Event::KeyUp { key: key_of(event), mods: mods_of(event.modifierFlags()) });
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            self.emit(Event::ModsChanged(mods_of(event.modifierFlags())));
        }

        // Keys with Command come here first, before any menu sees them. The surface has the
        // whole screen and the keyboard with it: all of them are its own.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let ours = !self.ivars().closed.get() && event.modifierFlags().contains(NSEventModifierFlags::Command);
            if ours {
                self.emit(Event::KeyDown { key: key_of(event), mods: mods_of(event.modifierFlags()), repeat: event.isARepeat() });
            }
            ours
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &cursor_for(self.ivars().cursor.get()));
        }
    }

    unsafe impl NSObjectProtocol for SurfaceView {}

    // What the system's input methods ask of something that can be typed into. Nothing typed
    // is kept here, so most of it has plain answers: there is no text to ask about.
    unsafe impl NSTextInputClient for SurfaceView {
        #[unsafe(method(insertText:replacementRange:))]
        unsafe fn insert_text(&self, string: &AnyObject, _replacement: NSRange) {
            self.ivars().composing.set(false);
            let text = plain_string(string);
            if !text.is_empty() {
                self.emit(Event::Text(text));
            }
        }

        #[unsafe(method(doCommandBySelector:))]
        unsafe fn do_command(&self, selector: Sel) {
            // Return's key press was reported already. What it types is a new line, as text.
            if selector == sel!(insertNewline:) || selector == sel!(insertLineBreak:) || selector == sel!(insertNewlineIgnoringFieldEditor:) {
                self.emit(Event::Text("\n".to_string()));
            }
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        unsafe fn set_marked_text(&self, string: &AnyObject, _selected: NSRange, _replacement: NSRange) {
            self.ivars().composing.set(!plain_string(string).is_empty());
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.ivars().composing.set(false);
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            NSRange { location: 0, length: 0 }
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            if self.ivars().composing.get() { NSRange { location: 0, length: 1 } } else { NSRange { location: NOT_FOUND, length: 0 } }
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            self.ivars().composing.get()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        unsafe fn attributed_substring(&self, _range: NSRange, _actual: NSRangePointer) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        // Where an input method should put its list of candidates: by the pointer, which is
        // where typing on a capture starts.
        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        unsafe fn first_rect(&self, _range: NSRange, _actual: NSRangePointer) -> NSRect {
            let at = NSEvent::mouseLocation();
            NSRect { origin: NSPoint { x: at.x, y: at.y - 24.0 }, size: CGSize { width: 1.0, height: 24.0 } }
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> NSUInteger {
            0
        }
    }
);

/// `NSNotFound`.
const NOT_FOUND: NSUInteger = isize::MAX as NSUInteger;

/// The text of what an input method hands over, which is a string or an attributed one.
fn plain_string(object: &AnyObject) -> String {
    if let Some(text) = object.downcast_ref::<NSString>() {
        text.to_string()
    } else if let Some(text) = object.downcast_ref::<NSAttributedString>() {
        text.string().to_string()
    } else {
        String::new()
    }
}

fn mods_of(flags: NSEventModifierFlags) -> Mods {
    Mods {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        cmd: flags.contains(NSEventModifierFlags::Command),
    }
}

/// A key by where it is on the keyboard, for the keys that are the same on every layout.
fn named_key(code: u16) -> Option<Key> {
    Some(match code {
        53 => Key::Escape,
        36 | 76 => Key::Return,
        48 => Key::Tab,
        49 => Key::Space,
        51 => Key::Backspace,
        117 => Key::Delete,
        123 => Key::Left,
        124 => Key::Right,
        125 => Key::Down,
        126 => Key::Up,
        115 => Key::Home,
        119 => Key::End,
        116 => Key::PageUp,
        121 => Key::PageDown,
        _ => {
            let name = super::hotkey::name_from_code(code)?;
            return name.strip_prefix('F').and_then(|n| n.parse().ok()).filter(|n| (1..=20).contains(n)).map(Key::F);
        }
    })
}

/// The letter or digit a key press stands for, from the text the system gives for it.
fn letter(text: Option<Retained<NSString>>) -> Option<char> {
    let text = text?.to_string();
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

fn key_of(event: &NSEvent) -> Key {
    let code = event.keyCode();
    if let Some(key) = named_key(code) {
        return key;
    }
    // With Command held the system says which Latin letter a shortcut means, even on a
    // keyboard layout that types another script. Without it, the letter the layout types. And
    // if neither is a letter, the one printed on a US keyboard's key.
    let command = event.modifierFlags().contains(NSEventModifierFlags::Command);
    let typed = if command { letter(event.characters()) } else { None };
    typed
        .or_else(|| letter(event.charactersIgnoringModifiers()))
        .or_else(|| super::hotkey::name_from_code(code).filter(|name| name.len() == 1).and_then(|name| name.chars().next()))
        .map_or(Key::Other(code), Key::Char)
}

/// Whether text is something a key types, rather than the private characters AppKit uses for
/// arrows and function keys, or a control code.
fn types_something(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&c))
}

// The plain up-down and left-right arrows are marked as old in favour of calls that only
// macOS 15 and later have.
#[allow(deprecated)]
fn cursor_for(cursor: Cursor) -> Retained<NSCursor> {
    // The diagonal arrows are public only from macOS 15. Before that they're the same ones
    // windows have always resized with, under a private name.
    let diagonal = |position: NSCursorFrameResizePosition, old: Sel| -> Retained<NSCursor> {
        // Class methods are the metaclass's to answer for.
        let class = NSCursor::class();
        if class.metaclass().responds_to(sel!(frameResizeCursorFromPosition:inDirections:)) {
            return NSCursor::frameResizeCursorFromPosition_inDirections(position, NSCursorFrameResizeDirections::All);
        }
        let found: Option<Retained<NSCursor>> = if class.metaclass().responds_to(old) { unsafe { msg_send![class, performSelector: old] } } else { None };
        found.unwrap_or_else(NSCursor::crosshairCursor)
    };
    match cursor {
        Cursor::Arrow => NSCursor::arrowCursor(),
        Cursor::Cross => NSCursor::crosshairCursor(),
        Cursor::Hand => NSCursor::pointingHandCursor(),
        Cursor::Text => NSCursor::IBeamCursor(),
        Cursor::Move => NSCursor::openHandCursor(),
        Cursor::ResizeNS => NSCursor::resizeUpDownCursor(),
        Cursor::ResizeWE => NSCursor::resizeLeftRightCursor(),
        Cursor::ResizeNWSE => diagonal(NSCursorFrameResizePosition::TopLeft, sel!(_windowResizeNorthWestSouthEastCursor)),
        Cursor::ResizeNESW => diagonal(NSCursorFrameResizePosition::TopRight, sel!(_windowResizeNorthEastSouthWestCursor)),
    }
}

impl SurfaceView {
    /// Where an event happened, in device pixels from the top-left corner.
    fn position(&self, event: &NSEvent) -> (i32, i32) {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        let scale = self.ivars().scale;
        ((at.x * scale).floor() as i32, (at.y * scale).floor() as i32)
    }

    /// Tell the handler. A panic in it stops here, with the capture closed on every display so
    /// that no screen is left covered.
    fn emit(&self, event: Event) {
        let state = self.ivars();
        if state.closed.get() {
            return;
        }
        // Kept alive until this returns, whatever the handler closes or lets go of.
        let _alive = self.retain();
        let Some(mut handler) = state.handler.borrow_mut().take() else { return };
        let survived = crash::guard(|| handler(event)).is_some();
        if !survived {
            self.shut();
            super::overlay::close();
            crash::report("The capture");
        } else if !state.closed.get() {
            *state.handler.borrow_mut() = Some(handler);
        }
    }

    fn on_key_down(&self, event: &NSEvent) {
        let state = self.ivars();
        let mods = mods_of(event.modifierFlags());
        if !state.text_input.get() {
            self.emit(Event::KeyDown { key: key_of(event), mods, repeat: event.isARepeat() });
            // What the key types, taken straight from the key press.
            if !mods.cmd && !mods.ctrl {
                let typed = event.characters().map(|text| text.to_string()).unwrap_or_default();
                if types_something(&typed) {
                    self.emit(Event::Text(typed));
                }
            }
            return;
        }
        // A key pressed while an input method is composing belongs to the input method:
        // Return there accepts what's composed, and isn't Return to anyone else.
        if !state.composing.get() {
            self.emit(Event::KeyDown { key: key_of(event), mods, repeat: event.isARepeat() });
            if state.closed.get() || !state.text_input.get() {
                return;
            }
        }
        // The input system answers through `insertText:` and its neighbours above.
        self.interpretKeyEvents(&NSArray::from_slice(&[event]));
    }

    /// Take the surface off the screen and stop everything that could call back.
    fn shut(&self) {
        let state = self.ivars();
        if state.closed.replace(true) {
            return;
        }
        for (_, timer) in state.timers.borrow_mut().drain() {
            timer.invalidate();
        }
        if let Some(timer) = state.frame_timer.borrow_mut().take() {
            timer.invalidate();
        }
        if let Some(window) = self.window() {
            capture::stop_leaving_out(window.windowNumber() as u32);
            window.orderOut(None);
        }
        // Whatever the handler holds goes with it, unless it's the one running now: then it's
        // let go of when it returns.
        state.handler.borrow_mut().take();
    }

    fn timer(&self, seconds: f64, repeats: bool, event: Event) -> Retained<NSTimer> {
        let view = Weak::from_retained(&self.retain());
        let fire = RcBlock::new(move |_timer: std::ptr::NonNull<NSTimer>| {
            if let Some(view) = view.load() {
                view.emit(event.clone());
            }
        });
        let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(seconds, repeats, &fire) };
        // In the common modes, so that it goes on while a menu or a dialog has the run loop.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        timer
    }
}

/// One window on one display. Dropping it closes it.
pub struct Surface {
    window: Retained<SurfaceWindow>,
    view: Retained<SurfaceView>,
    /// How often the display shows a new frame.
    frame_seconds: f64,
}

fn new_buffer(w: u32, h: u32) -> Option<Retained<IOSurface>> {
    let number = |n: u32| -> Retained<AnyObject> { Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_u32(n)))) };
    let keys: [&IOSurfacePropertyKey; 4] = unsafe { [IOSurfacePropertyKeyWidth, IOSurfacePropertyKeyHeight, IOSurfacePropertyKeyBytesPerElement, IOSurfacePropertyKeyPixelFormat] };
    let values = [number(w), number(h), number(4), number(u32::from_be_bytes(*b"BGRA"))];
    let properties = NSDictionary::from_retained_objects(&keys, &values);
    let buffer = IOSurface::initWithProperties(IOSurface::alloc(), &properties)?;
    // Tagged sRGB, so the window server converts to the display's own colours on the GPU.
    unsafe { buffer.setAttachment_forKey(&NSString::from_str("kCGColorSpaceSRGB"), &NSString::from_str("IOSurfaceColorSpace")) };
    Some(buffer)
}

impl Surface {
    /// Make a window covering `display`. It isn't shown yet: present a first frame, then
    /// [`Surface::show`]. `handler` is told everything that happens on it, on the main thread.
    pub fn open(display: &Display, options: Options, handler: impl FnMut(Event) + 'static) -> Option<Surface> {
        let mtm = MainThreadMarker::new()?;
        let (w, h) = (display.pixels.w.max(1) as u32, display.pixels.h.max(1) as u32);
        // AppKit measures up from the bottom of the display the menu bar is on.
        let main_height = capture::displays().iter().find(|d| d.frame.x == 0 && d.frame.y == 0).map_or(display.frame.h, |d| d.frame.h);
        let frame = NSRect {
            origin: CGPoint { x: display.frame.x as f64, y: (main_height - display.frame.y - display.frame.h) as f64 },
            size: CGSize { width: display.frame.w as f64, height: display.frame.h as f64 },
        };
        let state = State {
            handler: RefCell::new(Some(Box::new(handler))),
            size: (w, h),
            scale: display.scale as f64,
            buffers: [new_buffer(w, h)?, new_buffer(w, h)?],
            showing: Cell::new(0),
            // Neither has been given anything yet.
            behind: std::array::from_fn(|_| RefCell::new(vec![IRect::new(0, 0, w as i32, h as i32)])),
            paint_wanted: Cell::new(false),
            cursor: Cell::new(Cursor::Cross),
            timers: RefCell::new(HashMap::new()),
            frame_timer: RefCell::new(None),
            text_input: Cell::new(false),
            composing: Cell::new(false),
            closed: Cell::new(false),
        };
        let window: Retained<SurfaceWindow> = unsafe {
            msg_send![SurfaceWindow::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::Borderless, backing: NSBackingStoreType::Buffered, defer: false]
        };
        let view: Retained<SurfaceView> = {
            let view = SurfaceView::alloc(mtm).set_ivars(state);
            unsafe { msg_send![super(view), initWithFrame: NSRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: frame.size }] }
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setLevel(NSScreenSaverWindowLevel);
        window.setHasShadow(false);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        // On every Space, over full-screen apps too, and out of Mission Control and Cmd-Tab.
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setAcceptsMouseMovedEvents(true);
        view.setWantsLayer(true);
        view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::OnSetNeedsDisplay);
        if let Some(layer) = view.layer() {
            // One buffer pixel to one device pixel, with nothing smoothed if it's ever off by one.
            layer.setContentsScale(display.scale as f64);
            unsafe {
                layer.setMagnificationFilter(kCAFilterNearest);
                layer.setMinificationFilter(kCAFilterNearest);
            }
        }
        let tracking = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                view.bounds(),
                NSTrackingAreaOptions::MouseMoved | NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveAlways | NSTrackingAreaOptions::InVisibleRect,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&tracking);
        window.setContentView(Some(&view));
        window.setFrame_display(frame, false);
        let per_second = NSScreen::screens(mtm).iter().map(|screen| screen.maximumFramesPerSecond()).max().unwrap_or(60).clamp(30, 240);
        let surface = Surface { window, view, frame_seconds: 1.0 / per_second as f64 };
        surface.set_see_through(options.see_through);
        surface.set_kept_out_of_captures(options.kept_out_of_captures);
        Some(surface)
    }

    /// The size of the surface, and of the buffer it shows, in device pixels.
    pub fn size(&self) -> (u32, u32) {
        self.view.ivars().size
    }

    /// Device pixels per point: 2 on a Retina display.
    pub fn scale(&self) -> f32 {
        self.view.ivars().scale as f32
    }

    /// The window server's number for the window (`CGWindowID`).
    pub fn window_number(&self) -> u32 {
        self.window.windowNumber() as u32
    }

    /// Put the window on the screen, in front, with the keyboard. Once closed it stays closed.
    pub fn show(&self) {
        if self.view.ivars().closed.get() {
            return;
        }
        if let Some(mtm) = MainThreadMarker::new() {
            // Typing, and choosing the pointer's shape, are for the app in front.
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        }
        self.window.makeKeyAndOrderFront(None);
        self.window.makeFirstResponder(Some(&self.view));
    }

    /// Give this window the keyboard, without bringing anything else forward.
    pub fn take_keyboard(&self) {
        if self.window.isKeyWindow() {
            return;
        }
        self.window.makeKeyWindow();
        self.window.makeFirstResponder(Some(&self.view));
    }

    /// Take the window off the screen, for good. Nothing is reported after this.
    pub fn close(&self) {
        self.view.shut();
    }

    /// Whether the desktop shows through where the buffer isn't opaque.
    pub fn set_see_through(&self, on: bool) {
        self.window.setOpaque(!on);
        let behind = if on { NSColor::clearColor() } else { NSColor::blackColor() };
        self.window.setBackgroundColor(Some(&behind));
        // Said outright, so that a click on a see-through part doesn't fall to the window
        // beneath. A buffer that is fully clear somewhere should still not rely on it: keep
        // some alpha everywhere the pointer matters.
        self.window.setIgnoresMouseEvents(false);
        if let Some(layer) = self.view.layer() {
            layer.setOpaque(!on);
        }
    }

    /// Keep the window out of screen captures, or let it be captured again. Prism's own
    /// captures go by the window's number. Other apps' go by the window's sharing type, which
    /// newer versions of macOS no longer honour for every way of capturing.
    pub fn set_kept_out_of_captures(&self, on: bool) {
        self.window.setSharingType(if on { NSWindowSharingType::None } else { NSWindowSharingType::ReadOnly });
        if on {
            capture::leave_out(self.window_number());
        } else {
            capture::stop_leaving_out(self.window_number());
        }
    }

    /// Show the parts `dirty` of `pixels`, the whole buffer, now.
    pub fn present(&self, pixels: &[u8], dirty: &[IRect]) -> bool {
        let state = self.view.ivars();
        let (w, h) = state.size;
        let whole = IRect::new(0, 0, w as i32, h as i32);
        let dirty: Vec<IRect> = dirty.iter().map(|r| r.intersect(&whole)).filter(|r| !r.is_empty()).collect();
        if pixels.len() != w as usize * h as usize * 4 || state.closed.get() {
            return false;
        }
        if dirty.is_empty() {
            return true;
        }
        // Into the buffer that isn't showing: what's new, and what it missed last time round.
        let next = 1 - state.showing.get();
        let buffer = &state.buffers[next];
        if buffer.lockWithOptions_seed(IOSurfaceLockOptions(0), std::ptr::null_mut()) != 0 {
            return false;
        }
        let mut behind = state.behind[next].take();
        gather(&mut behind, &dirty);
        let stride = buffer.bytesPerRow() as usize;
        let base = buffer.baseAddress().as_ptr() as *mut u8;
        for area in behind {
            let row = area.w as usize * 4;
            for y in area.y..area.bottom() {
                let from = (y as usize * w as usize + area.x as usize) * 4;
                // Inside both: each area is inside the surface, and both are the surface's size.
                unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr().add(from), base.add(y as usize * stride + area.x as usize * 4), row) };
            }
        }
        buffer.unlockWithOptions_seed(IOSurfaceLockOptions(0), std::ptr::null_mut());
        // The one about to leave the screen hasn't seen this frame's changes.
        let was = state.showing.replace(next);
        gather(&mut state.behind[was].borrow_mut(), &dirty);
        if let Some(layer) = self.view.layer() {
            let contents: &AnyObject = buffer;
            unsafe { layer.setContents(Some(contents)) };
        }
        true
    }

    /// Something changed: ask to paint. An [`Event::Paint`] follows, once for however many of
    /// these come before the next frame.
    pub fn request_paint(&self) {
        let state = self.view.ivars();
        if state.closed.get() {
            return;
        }
        state.paint_wanted.set(true);
        self.view.setNeedsDisplay(true);
    }

    /// Send one [`Event::Frame`], a display refresh from now, after any input that's waiting.
    /// Returns false if it won't come.
    pub fn request_frame(&self) -> bool {
        let state = self.view.ivars();
        if state.closed.get() {
            return false;
        }
        // A fresh one-shot each time: nothing ticks unless a frame was asked for.
        let timer = self.view.timer(self.frame_seconds, false, Event::Frame);
        if let Some(old) = state.frame_timer.borrow_mut().replace(timer) {
            old.invalidate();
        }
        true
    }

    /// Send [`Event::Timer`] with `id` every `ms` milliseconds until [`Surface::stop_timer`].
    pub fn start_timer(&self, id: u32, ms: u32) {
        let state = self.view.ivars();
        if state.closed.get() {
            return;
        }
        let timer = self.view.timer(ms.max(1) as f64 / 1000.0, true, Event::Timer(id));
        if let Some(old) = state.timers.borrow_mut().insert(id, timer) {
            old.invalidate();
        }
    }

    pub fn stop_timer(&self, id: u32) {
        if let Some(timer) = self.view.ivars().timers.borrow_mut().remove(&id) {
            timer.invalidate();
        }
    }

    /// Give the pointer a shape while it's over the surface.
    pub fn set_cursor(&self, cursor: Cursor) {
        if self.view.ivars().cursor.replace(cursor) != cursor {
            self.window.invalidateCursorRectsForView(&self.view);
            // Straight away too: the rectangles are only looked at when the pointer next moves.
            if self.window.isKeyWindow() {
                cursor_for(cursor).set();
            }
        }
    }

    /// Whether typing goes through the system's input methods (dead keys, composed scripts).
    /// Off, a key's own character is reported as it's pressed, which is what one-key shortcuts
    /// want whatever keyboard layout or input method is in use.
    pub fn set_text_input(&self, on: bool) {
        let state = self.view.ivars();
        if state.text_input.replace(on) != on && !on && state.composing.replace(false) {
            // Whatever was half composed is dropped.
            if let Some(context) = self.view.inputContext() {
                context.discardMarkedText();
            }
        }
    }

    /// Put the pointer at a point of the surface, in device pixels.
    pub fn move_pointer(&self, display: &Display, x: i32, y: i32) {
        let (px, py) = display.to_points(display.pixels.x + x, display.pixels.y + y);
        objc2_core_graphics::CGWarpMouseCursorPosition(CGPoint { x: px, y: py });
        // Moving it by hand makes the system hold the real mouse still for a moment after,
        // unless told the two still belong together.
        objc2_core_graphics::CGAssociateMouseAndMouseCursorPosition(true);
    }

    /// The window, for a dialog that has to come up in front of it.
    pub fn window(&self) -> &NSWindow {
        &self.window
    }

    /// Hand `event` to the surface as if the system had: for driving it from a script, with
    /// nothing sent to any other app.
    pub fn deliver(&self, event: &NSEvent) {
        // The app hands keys with Command to the window by another door than the rest.
        let command_key = event.r#type() == objc2_app_kit::NSEventType::KeyDown && event.modifierFlags().contains(NSEventModifierFlags::Command);
        if !(command_key && self.window.performKeyEquivalent(event)) {
            self.window.sendEvent(event);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.view.shut();
        self.window.close();
    }
}

/// The modifier keys held down right now.
pub fn mods_now() -> Mods {
    mods_of(NSEvent::modifierFlags_class())
}

/// Whether the system is set to keep motion down (Accessibility, Display, Reduce motion).
pub fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_that_sit_in_one_place_are_named() {
        assert_eq!(named_key(53), Some(Key::Escape));
        assert_eq!((named_key(36), named_key(76)), (Some(Key::Return), Some(Key::Return)), "Return, and Enter on the number pad");
        assert_eq!((named_key(51), named_key(117)), (Some(Key::Backspace), Some(Key::Delete)));
        assert_eq!((named_key(122), named_key(90)), (Some(Key::F(1)), Some(Key::F(20))));
        assert_eq!(named_key(0), None, "a letter depends on the layout");
    }

    #[test]
    fn only_what_a_key_types_is_text() {
        assert!(types_something("a") && types_something("\u{00E9}") && types_something("\u{65E5}"));
        assert!(!types_something("") && !types_something("\r") && !types_something("\u{1B}"));
        assert!(!types_something("\u{F700}"), "the up arrow, as AppKit spells it");
    }
}
