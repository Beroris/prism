//! The capture overlay, the same on every system: the frozen screen, choosing a region or a
//! window, the toolbar, drawing on the capture, the magnifier.
//!
//! Everything here is drawn in software into a buffer of pixels, and nothing here calls the
//! system. The app on each system (the host) owns the window. It hands the overlay what happens
//! in it (the pointer, keys, timers), and gives it the few things it has to ask for through
//! [`Host`]: the screen's pixels, text, timers, and somewhere to show a frame.
//!
//! One overlay covers one surface: on Windows the whole desktop across every monitor, elsewhere
//! usually one per monitor. All its coordinates are that surface's pixels, from its top-left
//! corner; `origin` is where that corner is on the screen.
//!
//! # What a host does
//!
//! 1. Captures the screen (or doesn't, to open live), makes its window and a [`Back`] buffer
//!    the size of it, and calls [`Overlay::new`] with a [`Setup`] and the user's [`Options`].
//!    The first frame is composed by the time that returns: show the window then.
//! 2. Passes on what happens in the window: `on_mouse_move`, `on_mouse_down`, `on_mouse_up`,
//!    `on_double_click`, `on_right_click`, `on_wheel`, `on_key`, `on_char`, `on_modifier`,
//!    `on_timer`, `on_frame`, `on_pointer_lost`. After each, it sets the pointer to
//!    [`Overlay::cursor`].
//! 3. Shows frames. An ordinary window is asked to paint through [`Host::request_paint`]: when
//!    the system is ready for a frame the host calls [`Overlay::paint`], which says what parts
//!    of the back buffer changed, shows those, and calls [`Overlay::painted`]. A see-through
//!    window is handed each frame as it's made, through [`Host::present`].
//! 4. After every call into the overlay, asks [`Overlay::take_finished`]. Once that gives a
//!    [`Finished`], the capture is over: the host closes its window first, then copies, saves
//!    or reads the text, as the [`Outcome`] says, and remembers the tool and style for next time.
//!
//! `Overlay::offscreen`, `scene` and `compose_all` draw the overlay in a scripted state with
//! no window at all, for checking a host's text and pixels against another system's.

pub mod a11y;
pub mod damage;
pub mod overlay;
#[cfg(test)]
mod testing;
pub mod ui;

pub use overlay::{AWAY, Finished, Mode, Options, Outcome, Overlay, Setup};

use prism_core::render::{TextMask, TextRaster};
use prism_core::{IRect, Image};
use std::rc::Rc;

/// Text, measured and drawn by the system the overlay runs on.
pub trait Text: TextRaster {
    /// How wide and high `text` is at `px` pixels. It may hold newlines, and no text at all
    /// still measures one line high.
    fn measure(&self, text: &str, px: f32, bold: bool) -> (i32, i32);

    /// `text` drawn, as how much of each pixel it covers. The same few labels are asked for
    /// frame after frame, so a host does well to keep what it has drawn.
    fn mask(&self, text: &str, px: f32, bold: bool) -> Option<Rc<TextMask>>;
}

/// The pixels a frame is put together in: BGRA, premultiplied, top-down, the size of the
/// overlay, as `prism_core::Image` holds them. The host makes it, in whatever form its window
/// can show fastest, and the overlay keeps it.
pub trait Back {
    fn pixels(&mut self) -> &mut [u8];
}

impl Back for Vec<u8> {
    fn pixels(&mut self) -> &mut [u8] {
        self
    }
}

/// A monitor an overlay covers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    /// Where it is, in the overlay's own pixels.
    pub rect: IRect,
    /// How much bigger than 96 dots an inch the interface is drawn on it: 1.0, 1.5, 2.0 and so on.
    pub scale: f32,
}

/// The keys held down along with a key press or a click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    /// The key that copies with C and saves with S: Ctrl, or Command on a Mac.
    pub ctrl: bool,
    pub alt: bool,
}

/// A key press, as far as the overlay tells keys apart. What a key types comes separately, as
/// text, through [`Overlay::on_char`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    /// A letter key, as its capital: `Letter('C')`. Only looked at with [`Mods::ctrl`] held.
    Letter(char),
    Other,
}

/// The overlay's timers. Each runs until it's stopped, and the host calls
/// [`Overlay::on_timer`] every time one comes round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// Blinks the caret while text is being typed.
    Caret,
    /// The delay before a button's tooltip shows.
    Tip,
    /// How long the size of the brush shows by the pointer after it changes.
    Brush,
}

/// The pointer's shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    /// The ordinary one, over a part of the toolbar where a click does nothing.
    Arrow,
    Cross,
    Hand,
    Move,
    Text,
    /// Resizing: up and down, left and right, and the two diagonals.
    SizeNS,
    SizeWE,
    SizeNWSE,
    SizeNESW,
}

/// What the overlay asks of the window it's shown in.
///
/// A host is a handle on its window: every method takes `&self`, and none of them may call back
/// into the overlay before returning. Where the system does that anyway (Windows sends a window
/// messages from inside the calls that hide it or let go of the mouse), the overlay is written
/// to stand it: it never has a drag or anything else half done when it calls the host.
///
/// Points and rectangles given to a host are on the screen, in pixels, except the parts of a
/// frame to show (`present`), which are in the overlay's own pixels: those are the window's too.
pub trait Host {
    type Text: Text;
    type Back: Back;

    /// Whether there's a window at all. There's none for an overlay made only for a picture of
    /// it, or for a test: nothing is asked of the window then, and nothing waits on it.
    fn shown(&self) -> bool;

    /// The keys held down right now.
    fn mods(&self) -> Mods;

    /// Whether the system's setting for animations is on. Off, everything jumps into place.
    fn motion(&self) -> bool {
        true
    }

    /// An ordinary window: something changed, so call [`Overlay::paint`] when the system is
    /// next ready for a frame. Asked for many times before that, one paint shows it all.
    fn request_paint(&self);

    /// A see-through window, which is used while the screen is still live and isn't asked to
    /// paint: show the parts `dirty` of the back buffer now. Returns whether the system took it.
    fn present(&self, back: &Self::Back, dirty: &[IRect]) -> bool;

    fn start_timer(&self, timer: Timer, ms: u32);
    fn stop_timer(&self, timer: Timer);

    /// Call [`Overlay::on_frame`] once, soon, after any input that's waiting. Returns false if
    /// it won't be called, as with no window.
    fn request_frame(&self) -> bool;

    /// Wait until the screen has shown the last frame, so animation keeps step with it. A host
    /// whose system paces frames itself does nothing here.
    fn wait_for_frame(&self) {}

    /// Keep getting the pointer's moves while a button is held, even outside the window.
    fn capture_pointer(&self) {}
    fn release_pointer(&self) {}

    /// Put the pointer at this point of the screen: the arrow keys fine-tune where a region
    /// starts. A system that doesn't allow it does nothing.
    fn move_pointer(&self, _x: i32, _y: i32) {}

    /// Live only: the screen under the overlay as it is now, the size of the overlay, without
    /// the overlay in it. The host hides its window for the moment if it can't be left out.
    fn grab_screen(&self, with_pointer: bool) -> Option<Image>;

    /// Live only: a few pixels of the screen around the pointer, for the magnifier. Asked for
    /// on every move of the mouse, so it has to be quick.
    fn grab_around(&self, area: IRect) -> Option<Image>;

    /// Ask where to save, once the key press that wanted it has been dealt with, then call
    /// [`Overlay::save_as_answer`] with the answer.
    fn ask_where_to_save(&self);

    /// Whether a screen reader has asked about this window. The tree is only built if so.
    fn accessible_wanted(&self) -> bool {
        false
    }

    /// What the overlay shows now, for a screen reader.
    fn publish_accessible(&self, _tree: a11y::Tree) {}
}
