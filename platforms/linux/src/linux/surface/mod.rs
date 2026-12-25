//! The windows the capture overlay is drawn on: borderless, over the whole of a monitor, above
//! the panels and docks, showing a buffer of pixels one to one in device pixels.
//!
//! Nothing here knows about the overlay. A caller gives the monitors to cover and gets a
//! [`Session`]: the windows, somewhere to show pixels, the pointer's shape, timers. What happens
//! in the windows comes back as [`Event`]s through a [`Handler`], in device pixels from each
//! window's top-left corner.
//!
//! - On Wayland there's one window to a monitor, since every monitor has a scale of its own and
//!   a window can't span them: a layer-shell surface on the overlay layer where the compositor
//!   has that, and a full-screen window where it doesn't (GNOME).
//! - On X11 there's one window over the whole desktop, which the window manager leaves alone.
//!
//! A session runs on the thread that calls [`run`], with a connection of its own, until
//! [`Session::close`]. Another thread reaches it through its [`Waker`].

mod wayland;
mod x11;

use super::capture::{self, Monitor};
use super::session::{self, Display};
use prism_core::IRect;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How a session's windows are made.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Windows the desktop shows through wherever a pixel isn't opaque. Asked for, not promised:
    /// X11 needs a compositing manager and a 32-bit visual for it, and gives opaque windows
    /// without them.
    pub see_through: bool,
    /// The desktop's word that the user asked for this just now (an activation token), which
    /// lets a Wayland compositor give the new window the keyboard.
    pub token: Option<String>,
}

/// One window.
#[derive(Clone, Debug)]
pub struct WindowInfo {
    /// Where it is in the desktop's pixel space (see `capture`), and its size in device pixels:
    /// the size of the buffer it shows.
    pub rect: IRect,
    /// How much bigger than 96 dots an inch the interface is drawn on it.
    pub scale: f32,
    /// The monitors it covers, from its own top-left corner.
    pub monitors: Vec<prism_overlay::Monitor>,
}

/// The keys held down along with a key or a click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// The pointer's shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cursor {
    Arrow,
    Cross,
    Hand,
    Text,
    Move,
    /// Resizing: up and down, left and right, and the two diagonals.
    SizeNS,
    SizeWE,
    SizeNWSE,
    SizeNESW,
}

/// What happens in a window. Points are in the window's device pixels, from its top-left.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    PointerMove { x: i32, y: i32 },
    /// The pointer has gone to another window or another monitor.
    PointerLeave,
    Button { button: Button, down: bool, x: i32, y: i32 },
    /// The second press of a double click with the left button. It comes instead of that
    /// press, and the button's release follows as usual.
    DoubleClick { x: i32, y: i32 },
    /// One step of the wheel, or as much of a touchpad's scrolling as makes one.
    Scroll { up: bool },
    /// A key went down, or is repeating. `sym` is its xkb keysym in the layout in use, `code`
    /// its place on the keyboard (an evdev code), and `text` what it types, composed with any
    /// dead key before it. Empty for a key that types nothing.
    KeyDown { sym: u32, code: u32, text: String },
    KeyUp { sym: u32, code: u32 },
    /// Text from an input method, for scripts that take more than a key to a letter. Only
    /// while [`Session::text_input`] is on.
    Text(String),
    /// The held keys changed. Comes after the key that changed them.
    Mods(Mods),
    /// A timer started with [`Session::start_timer`] came round.
    Timer(u32),
    /// The frame asked for with [`Session::request_frame`].
    Frame,
    /// The window got or lost the keyboard.
    Focus(bool),
    /// Someone used the session's [`Waker`].
    Wake,
    /// The desktop asks for the window to close.
    CloseRequested,
}

/// What a session's owner does with it.
pub trait Handler {
    fn event(&mut self, session: &mut dyn Session, window: usize, event: Event);

    /// Everything that was waiting has been handed over: the moment to draw. A window takes a
    /// frame when [`Session::ready`] says so.
    fn idle(&mut self, session: &mut dyn Session);
}

/// A session's windows, and what can be asked of them.
pub trait Session {
    fn windows(&self) -> &[WindowInfo];

    /// Whether the window will take a frame now. It won't while the screen hasn't yet shown the
    /// last one, which keeps drawing in step with the screen.
    fn ready(&self, window: usize) -> bool;

    /// Show the parts `dirty` of `pixels`: BGRA, premultiplied, top-down, the size of the window.
    /// The rest of the window stays as it was last shown. Returns whether it was taken; if not, try
    /// again at the next [`Handler::idle`].
    fn show(&mut self, window: usize, pixels: &[u8], dirty: &[IRect]) -> bool;

    fn set_cursor(&mut self, cursor: Cursor);

    /// Send [`Event::Timer`] with `id` every `ms` from now, until it's stopped. Starting one
    /// that's running starts it again.
    fn start_timer(&mut self, id: u32, ms: u32);
    fn stop_timer(&mut self, id: u32);

    /// Send [`Event::Frame`] to the window once, in step with the screen.
    fn request_frame(&mut self, window: usize);

    /// Put the pointer at this point of a window, where the desktop allows.
    fn move_pointer(&mut self, window: usize, x: i32, y: i32);

    fn mods(&self) -> Mods;

    /// The window the pointer is in and where, as far as the session has been told.
    fn pointer(&self) -> Option<(usize, i32, i32)>;

    /// Turn the input method on or off: on while text is being typed, so that key presses go
    /// to the overlay's own shortcuts the rest of the time.
    fn text_input(&mut self, on: bool);

    /// The window as the desktop's file chooser wants its parent named, where it can be.
    fn parent_handle(&self, window: usize) -> Option<String>;

    /// Take the windows off the screen and put them back, for a dialog that couldn't be seen
    /// behind them. Does nothing where a dialog can be put in front.
    fn set_visible(&mut self, visible: bool);

    /// A way for another thread to get [`Event::Wake`] sent.
    fn waker(&self) -> Waker;

    /// Close every window. [`run`] returns once the event in hand is done with.
    fn close(&mut self);
}

/// Wakes a session from another thread.
#[derive(Clone)]
pub struct Waker(Arc<dyn Fn() + Send + Sync>);

impl Waker {
    pub fn wake(&self) {
        (self.0)()
    }
}

/// Open a window on each of `monitors` (or one over them all) and run until the handler closes
/// the session. `make` is called once the windows exist, and returns the handler, or `None`
/// to give up: the windows aren't shown until the handler shows something in them.
pub fn run<H: Handler>(monitors: &[Monitor], options: Options, make: impl FnOnce(&mut dyn Session) -> Option<H>) -> Result<(), String> {
    if monitors.is_empty() {
        return Err("there's no monitor".into());
    }
    match session::display() {
        Display::Wayland => wayland::run(monitors, options, make),
        Display::X11 => x11::run(monitors, options, make),
        Display::None => Err("there's no display".into()),
    }
}

/// Copy the part `area` of one picture into the same place in another. Both are `width` pixels
/// across, at four bytes a pixel.
///
/// # Safety
/// Both must be long enough to hold all of `area`, which must have no negative corner.
unsafe fn copy_area(from: *const u8, to: *mut u8, width: i32, area: &IRect) {
    let row = area.w.max(0) as usize * 4;
    for y in area.y..area.bottom() {
        let at = (y as usize * width as usize + area.x as usize) * 4;
        unsafe { std::ptr::copy_nonoverlapping(from.add(at), to.add(at), row) };
    }
}

/// The timers of a session.
#[derive(Default)]
struct Timers(HashMap<u32, (Duration, Instant)>);

impl Timers {
    fn start(&mut self, id: u32, ms: u32) {
        let every = Duration::from_millis(ms.max(1) as u64);
        self.0.insert(id, (every, Instant::now() + every));
    }

    fn stop(&mut self, id: u32) {
        self.0.remove(&id);
    }

    /// The timers that have come round, each set for its next time.
    fn due(&mut self, now: Instant) -> Vec<u32> {
        let mut due: Vec<u32> = Vec::new();
        for (id, (every, at)) in self.0.iter_mut() {
            if *at <= now {
                due.push(*id);
                // From now, not from when it was due: a timer that fell behind doesn't fire
                // again and again to catch up.
                *at = now + *every;
            }
        }
        due.sort_unstable();
        due
    }

    fn next(&self) -> Option<Instant> {
        self.0.values().map(|(_, at)| *at).min()
    }
}

/// Tells a double click from two clicks.
#[derive(Default)]
struct Clicks {
    last: Option<(Instant, i32, i32)>,
}

impl Clicks {
    /// A press of the left button at this point of a window drawn at `scale`: whether it's the
    /// second of a double click. A third press starts over.
    fn second(&mut self, now: Instant, x: i32, y: i32, scale: f32) -> bool {
        let near = (4.0 * scale).ceil() as i32;
        let double = self.last.is_some_and(|(at, lx, ly)| now.duration_since(at) <= Duration::from_millis(400) && (x - lx).abs() <= near && (y - ly).abs() <= near);
        self.last = if double { None } else { Some((now, x, y)) };
        double
    }
}

/// Turns a touchpad's smooth scrolling into steps of the wheel.
#[derive(Default)]
struct Scrolling {
    carried: f64,
}

impl Scrolling {
    /// How many steps `moved` more makes, in units where a wheel's step is 15: below zero is up.
    fn steps(&mut self, moved: f64) -> i32 {
        self.carried += moved;
        let steps = (self.carried / 15.0).trunc();
        self.carried -= steps * 15.0;
        steps as i32
    }
}

/// `--selftest-surface [ms]`: a dimmed, frozen picture of every monitor in a window over it,
/// which closes on Esc, on a click, or after `ms`. Prints what it saw, for checking a desktop
/// by hand.
pub fn selftest(ms: u64) -> i32 {
    struct Shown {
        pictures: Vec<Vec<u8>>,
        drawn: Vec<bool>,
        started: Instant,
        moves: usize,
        said: bool,
    }
    const END: u32 = 1;
    impl Handler for Shown {
        fn event(&mut self, session: &mut dyn Session, window: usize, event: Event) {
            match &event {
                Event::PointerMove { .. } => {
                    self.moves += 1;
                    return;
                }
                Event::Timer(END) => {
                    eprintln!("the pointer moved {} time(s)", self.moves);
                    session.close();
                }
                Event::KeyDown { sym, .. } if *sym == xkbcommon::xkb::keysyms::KEY_Escape => session.close(),
                Event::Button { down: false, .. } | Event::CloseRequested => session.close(),
                _ => {}
            }
            eprintln!("window {window}: {event:?}");
        }

        fn idle(&mut self, session: &mut dyn Session) {
            for window in 0..self.pictures.len() {
                if !self.drawn[window] && session.ready(window) {
                    let all = IRect::new(0, 0, session.windows()[window].rect.w, session.windows()[window].rect.h);
                    self.drawn[window] = session.show(window, &self.pictures[window], &[all]);
                }
            }
            if !self.said && self.drawn.iter().all(|d| *d) {
                self.said = true;
                eprintln!("shown {:?} after the windows were made", self.started.elapsed());
            }
        }
    }

    let grabbing = Instant::now();
    // Where the screen can't be captured (the X side of a Wayland session, for one), a plain
    // grey stands in for it: the window is what's being tried.
    let grabbed = capture::grab_monitors(false).unwrap_or_else(|_| {
        eprintln!("the screen couldn't be captured: showing grey instead");
        let grey = |m: &Monitor| prism_core::Image::from_bgra(m.rect.w as u32, m.rect.h as u32, vec![0x80; m.rect.w as usize * m.rect.h as usize * 4]);
        capture::monitors().into_iter().filter_map(|m| grey(&m).map(|img| (m, img))).collect()
    });
    eprintln!("captured {} monitor(s) in {:?}", grabbed.len(), grabbing.elapsed());
    let monitors: Vec<Monitor> = grabbed.iter().map(|(m, _)| m.clone()).collect();
    let ran = run(&monitors, Options::default(), |session| {
        let mut pictures = Vec::new();
        for info in session.windows() {
            eprintln!("window at {:?}, scale {}, over {} monitor(s)", info.rect, info.scale, info.monitors.len());
            // Each window's part of the desktop, at half brightness.
            let mut picture = vec![0u8; info.rect.w as usize * info.rect.h as usize * 4];
            for (m, img) in &grabbed {
                let part = m.rect.intersect(&info.rect);
                prism_core::image::copy_rect(&img.data, img.w, part.offset(-m.rect.x, -m.rect.y), &mut picture, info.rect.w as u32, part.x - info.rect.x, part.y - info.rect.y);
            }
            for px in picture.chunks_exact_mut(4) {
                px[0] /= 2;
                px[1] /= 2;
                px[2] /= 2;
                px[3] = 255;
            }
            pictures.push(picture);
        }
        session.set_cursor(Cursor::Cross);
        session.start_timer(END, ms.clamp(100, 60_000) as u32);
        Some(Shown { drawn: vec![false; pictures.len()], pictures, started: Instant::now(), moves: 0, said: false })
    });
    match ran {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("prism: {why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_quick_presses_in_one_place_are_a_double_click() {
        let mut clicks = Clicks::default();
        let t = Instant::now();
        assert!(!clicks.second(t, 100, 100, 1.0));
        assert!(clicks.second(t + Duration::from_millis(200), 102, 99, 1.0));
        // A third press starts a new pair.
        assert!(!clicks.second(t + Duration::from_millis(300), 102, 99, 1.0));
        // Too late, or too far.
        let mut clicks = Clicks::default();
        assert!(!clicks.second(t, 100, 100, 1.0));
        assert!(!clicks.second(t + Duration::from_millis(600), 100, 100, 1.0));
        assert!(!clicks.second(t + Duration::from_millis(700), 120, 100, 1.0));
        // On a denser screen the same hand's wobble is more pixels.
        assert!(clicks.second(t + Duration::from_millis(800), 127, 100, 2.0));
    }

    #[test]
    fn a_timer_comes_round_until_it_is_stopped() {
        let mut timers = Timers::default();
        timers.start(7, 100);
        timers.start(3, 50);
        let now = Instant::now();
        assert!(timers.due(now).is_empty());
        assert_eq!(timers.due(now + Duration::from_millis(120)), [3, 7]);
        // Each is set again from when it was dealt with.
        assert!(timers.due(now + Duration::from_millis(150)).is_empty());
        assert_eq!(timers.due(now + Duration::from_millis(175)), [3]);
        timers.stop(3);
        assert_eq!(timers.due(now + Duration::from_secs(5)), [7]);
        timers.stop(7);
        assert!(timers.next().is_none());
    }

    #[test]
    fn smooth_scrolling_adds_up_to_steps() {
        let mut scrolling = Scrolling::default();
        assert_eq!(scrolling.steps(6.0), 0);
        assert_eq!(scrolling.steps(6.0), 0);
        assert_eq!(scrolling.steps(6.0), 1);
        assert_eq!(scrolling.steps(-40.0), -2);
    }
}
