//! The capture overlay's windows: the Linux host for `prism-overlay`.
//!
//! A capture runs on a thread of its own, from the screen being captured to the last window
//! closing, and then says how it ended. The windows are `surface`'s: one overlay to each of
//! them, which is one to a monitor on Wayland and one over the whole desktop on X11.
//!
//! The overlay asks things of its window through `Host`, whose methods mustn't call back into
//! it. Here they only note what was asked ([`Asked`]); the notes are acted on as soon as the
//! call into the overlay returns.
//!
//! A region stays within one window. Until one is chosen, keys go to the window the pointer is
//! in; once one is, that window has the capture to itself and the others only stay dimmed.
//!
//! The screen is always captured first and shown frozen. Capturing while the screen stays live
//! isn't offered on Linux yet: see [`live_unavailable`].

use super::app::Ended;
use super::surface::{self, Button, Event, Session};
use super::text::PangoText;
use super::{capture, crash, look, session, util};
use prism_core::{IRect, Image};
use prism_overlay::damage::gather;
use prism_overlay::{AWAY, Cursor, Finished, Key, Mods, Options, Setup, Timer};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use xkbcommon::xkb::keysyms;

type Overlay = prism_overlay::Overlay<Window>;

/// What an overlay has asked of its window since it was last looked at.
#[derive(Default)]
struct Asked {
    paint: Cell<bool>,
    frame: Cell<bool>,
    /// Timers to start (with how often) and to stop, in the order asked.
    timers: RefCell<Vec<(Timer, Option<u32>)>>,
    /// Where to put the pointer, on the screen.
    pointer_to: Cell<Option<(i32, i32)>>,
    save_as: Cell<bool>,
    /// The keys held down, kept up to date by the window.
    mods: Cell<Mods>,
}

/// An overlay's handle on its window.
pub struct Window {
    motion: bool,
    /// None for an overlay no window shows.
    asked: Option<Rc<Asked>>,
}

impl prism_overlay::Host for Window {
    type Text = PangoText;
    type Back = Vec<u8>;

    fn shown(&self) -> bool {
        self.asked.is_some()
    }

    fn mods(&self) -> Mods {
        self.asked.as_ref().map(|a| a.mods.get()).unwrap_or_default()
    }

    fn motion(&self) -> bool {
        self.motion
    }

    fn request_paint(&self) {
        if let Some(asked) = &self.asked {
            asked.paint.set(true);
        }
    }

    /// Only a see-through window is handed frames this way, and there's none here.
    fn present(&self, _back: &Vec<u8>, _dirty: &[IRect]) -> bool {
        false
    }

    fn start_timer(&self, timer: Timer, ms: u32) {
        if let Some(asked) = &self.asked {
            asked.timers.borrow_mut().push((timer, Some(ms)));
        }
    }

    fn stop_timer(&self, timer: Timer) {
        if let Some(asked) = &self.asked {
            asked.timers.borrow_mut().push((timer, None));
        }
    }

    fn request_frame(&self) -> bool {
        match &self.asked {
            Some(asked) => {
                asked.frame.set(true);
                true
            }
            None => false,
        }
    }

    fn move_pointer(&self, x: i32, y: i32) {
        if let Some(asked) = &self.asked {
            asked.pointer_to.set(Some((x, y)));
        }
    }

    fn grab_screen(&self, _with_pointer: bool) -> Option<Image> {
        None
    }

    fn grab_around(&self, _area: IRect) -> Option<Image> {
        None
    }

    fn ask_where_to_save(&self) {
        if let Some(asked) = &self.asked {
            asked.save_as.set(true);
        }
    }
}

/// What the rest of the app sends a capture that's open.
enum Note {
    /// Prism is closing.
    Close,
    /// The file chooser's answer.
    SaveAs(Option<PathBuf>),
}

static OPEN: AtomicBool = AtomicBool::new(false);
/// How to reach the capture that's open.
static REACH: Mutex<Option<(mpsc::Sender<Note>, surface::Waker)>> = Mutex::new(None);

pub fn is_open() -> bool {
    OPEN.load(Ordering::SeqCst)
}

fn send(note: Note) {
    if let Some((notes, waker)) = &*REACH.lock().unwrap_or_else(|e| e.into_inner())
        && notes.send(note).is_ok()
    {
        waker.wake();
    }
}

/// Close the capture that's open, if there is one, without capturing.
pub fn close() {
    send(Note::Close);
}

/// Why capturing with the screen still live can't be offered here, for Settings to say. The
/// overlay would have to be a see-through window, and the screen under it read without it,
/// quickly enough to follow the pointer for the magnifier.
pub fn live_unavailable() -> Option<&'static str> {
    Some(match session::display() {
        session::Display::Wayland => "Not on Wayland yet: the desktop only gives an app a finished screenshot, which takes too long to follow the screen.",
        _ => "Not on Linux yet.",
    })
}

/// Capture the screen and open the overlay over it, on a thread of its own. `ended` is called
/// on that thread once the windows are gone, with how it went.
pub fn open(opts: Options, token: Option<String>, ended: impl FnOnce(Ended) + Send + 'static) {
    if OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("prism-overlay".into()).spawn(move || {
        let outcome = crash::guard(|| capture_and_run(opts, token));
        *REACH.lock().unwrap_or_else(|e| e.into_inner()) = None;
        OPEN.store(false, Ordering::SeqCst);
        ended(outcome.unwrap_or(Ended::Crashed));
    });
    if spawned.is_err() {
        OPEN.store(false, Ordering::SeqCst);
    }
}

fn capture_and_run(opts: Options, token: Option<String>) -> Ended {
    let started = std::time::Instant::now();
    let grabbed = match capture::grab_monitors(opts.capture_cursor) {
        Ok(grabbed) => grabbed,
        Err(why) => return Ended::CouldNotCapture(why),
    };
    let grabbing = started.elapsed();
    let monitors: Vec<capture::Monitor> = grabbed.iter().map(|(m, _)| m.clone()).collect();
    let on_screen = capture::windows();
    let finished: Rc<Cell<Option<Finished>>> = Rc::default();
    let result = finished.clone();
    let ran = surface::run(&monitors, surface::Options { see_through: false, token }, move |session| {
        let (notes, inbox) = mpsc::channel();
        *REACH.lock().unwrap_or_else(|e| e.into_inner()) = Some((notes, session.waker()));
        let motion = look::motion();
        let elsewhere = if session.windows().len() > 1 { AWAY } else { NOWHERE };
        let mut overlays = Vec::new();
        let mut asked = Vec::new();
        for (at, info) in session.windows().iter().enumerate() {
            // The window's part of the desktop, from the monitors' pictures.
            let mut base = Image::new(info.rect.w as u32, info.rect.h as u32);
            for (m, picture) in &grabbed {
                let part = m.rect.intersect(&info.rect);
                prism_core::image::copy_rect(&picture.data, picture.w, part.offset(-m.rect.x, -m.rect.y), &mut base.data, base.w, part.x - info.rect.x, part.y - info.rect.y);
            }
            let notes = Rc::new(Asked::default());
            // Where the pointer is isn't known on Wayland until it moves in a window: until
            // then it's nowhere on this one.
            let mouse = session.pointer().filter(|(window, ..)| *window == at).map_or(elsewhere, |(_, x, y)| (x, y));
            let setup = Setup {
                host: Window { motion, asked: Some(notes.clone()) },
                text: PangoText::new(),
                back: vec![0u8; info.rect.w as usize * info.rect.h as usize * 4],
                origin: (info.rect.x, info.rect.y),
                size: (info.rect.w as u32, info.rect.h as u32),
                base: Some(base),
                monitors: info.monitors.clone(),
                windows: on_screen.iter().map(|w| w.offset(-info.rect.x, -info.rect.y)).collect(),
                mouse,
            };
            // A region to open with belongs to the monitor it's on.
            let preset = opts.preset.filter(|r| !r.intersect(&info.rect).is_empty());
            overlays.push(Overlay::new(setup, Options { preset, ..same(&opts) }));
            asked.push(notes);
        }
        util::log(&format!("overlay: captured in {grabbing:?}, composed {:?} after the start", started.elapsed()));
        let mut open = Open { unshown: overlays.iter().map(|overlay: &Overlay| vec![overlay.bounds()]).collect(), overlays, asked, inbox, finished: result, active: 0, over: 0, choosing: None, hidden: false, typing: false, script: Script::from_env() };
        for at in 0..open.overlays.len() {
            open.after(session, at);
        }
        if open.script.is_some() {
            session.start_timer(SCRIPT, 40);
        }
        Some(open)
    });
    match ran {
        Ok(()) => finished.take().map_or(Ended::Finished(cancelled()), Ended::Finished),
        Err(why) => {
            util::log(&format!("overlay: {why}"));
            Ended::CouldNotCapture(capture::Failure::Other("The desktop wouldn't show Prism's window.".into()))
        }
    }
}

/// The options again, for the next window's overlay.
fn same(opts: &Options) -> Options {
    Options {
        mode: opts.mode,
        magnifier: opts.magnifier,
        capture_cursor: opts.capture_cursor,
        style: opts.style,
        palette: opts.palette.clone(),
        enter: opts.enter,
        finish_key: opts.finish_key,
        quick_finish: opts.quick_finish,
        auto_tool: opts.auto_tool,
        tool_keys: opts.tool_keys.clone(),
        toolbar_place: opts.toolbar_place,
        smoothing: opts.smoothing,
        live: false,
        preset: opts.preset,
        accent: opts.accent,
    }
}

/// A point that's on no monitor, for the only window there is when the pointer's place isn't
/// known yet: what's nearest is picked out, so Enter has something to capture. With more windows
/// than one it's [`AWAY`], or every monitor would look picked.
const NOWHERE: (i32, i32) = (-100_000, -100_000);
/// The timer that steps a script (see [`Script`]). An overlay's own timers are numbered from
/// its window: three to a window.
const SCRIPT: u32 = 1_000_000;

fn timer_id(window: usize, timer: Timer) -> u32 {
    window as u32 * TIMERS.len() as u32 + TIMERS.iter().position(|t| *t == timer).unwrap_or(0) as u32
}

const TIMERS: [Timer; 3] = [Timer::Caret, Timer::Tip, Timer::Brush];

/// A capture that ended with nothing to do, as when Prism closes under it.
fn cancelled() -> Finished {
    Finished { outcome: prism_overlay::Outcome::Cancel, tool: Default::default(), style: Default::default(), screen_rect: None }
}

/// A capture that's open: the overlays, one to a window.
struct Open {
    overlays: Vec<Overlay>,
    asked: Vec<Rc<Asked>>,
    /// The parts of each overlay's frame its window hasn't been given yet: all of it at first,
    /// composed as the overlay was made.
    unshown: Vec<Vec<IRect>>,
    inbox: mpsc::Receiver<Note>,
    finished: Rc<Cell<Option<Finished>>>,
    /// The window the pointer was last in: keys go to its overlay.
    active: usize,
    /// The window the pointer is over, which once a region is chosen may not be the one with it.
    over: usize,
    /// The window whose overlay is waiting for the file chooser.
    choosing: Option<usize>,
    /// The windows are off the screen, so that the file chooser isn't behind them.
    hidden: bool,
    /// Text is being typed somewhere, so the input method is on.
    typing: bool,
    script: Option<Script>,
}

fn shape(cursor: Cursor) -> surface::Cursor {
    match cursor {
        Cursor::Arrow => surface::Cursor::Arrow,
        Cursor::Cross => surface::Cursor::Cross,
        Cursor::Hand => surface::Cursor::Hand,
        Cursor::Move => surface::Cursor::Move,
        Cursor::Text => surface::Cursor::Text,
        Cursor::SizeNS => surface::Cursor::SizeNS,
        Cursor::SizeWE => surface::Cursor::SizeWE,
        Cursor::SizeNWSE => surface::Cursor::SizeNWSE,
        Cursor::SizeNESW => surface::Cursor::SizeNESW,
    }
}

/// A key as the overlay tells keys apart: by what it types in the layout in use, or, in a
/// layout with no Latin letters, by where it is on the keyboard, so Ctrl+C is the same key
/// for someone typing Russian or Greek.
fn key_of(sym: u32, code: u32) -> Key {
    match sym {
        keysyms::KEY_Escape => Key::Escape,
        keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_ISO_Enter => Key::Enter,
        keysyms::KEY_BackSpace => Key::Backspace,
        keysyms::KEY_Delete | keysyms::KEY_KP_Delete => Key::Delete,
        keysyms::KEY_Left | keysyms::KEY_KP_Left => Key::Left,
        keysyms::KEY_Right | keysyms::KEY_KP_Right => Key::Right,
        keysyms::KEY_Up | keysyms::KEY_KP_Up => Key::Up,
        keysyms::KEY_Down | keysyms::KEY_KP_Down => Key::Down,
        0x41..=0x5A => Key::Letter(sym as u8 as char),
        0x61..=0x7A => Key::Letter((sym as u8 as char).to_ascii_uppercase()),
        // A letter of another alphabet. The function keys and the like are 0xFF00 and up.
        0x100..=0xFDFF | 0x0100_0000.. => letter_at(code).map_or(Key::Other, Key::Letter),
        _ => Key::Other,
    }
}

/// The letter a key has on a QWERTY keyboard, from its place (an evdev code).
fn letter_at(code: u32) -> Option<char> {
    let (row, first) = match code {
        16..=25 => ("QWERTYUIOP", 16),
        30..=38 => ("ASDFGHJKL", 30),
        44..=50 => ("ZXCVBNM", 44),
        _ => return None,
    };
    row.chars().nth((code - first) as usize)
}

impl Open {
    /// The window a region has been chosen in, which then has the capture to itself.
    fn owner(&self) -> Option<usize> {
        self.overlays.iter().position(|overlay| overlay.selection_size().is_some())
    }

    /// Whether another window has the region, so this one takes no part.
    fn sidelined(&self, window: usize) -> bool {
        self.owner().is_some_and(|owner| owner != window)
    }

    /// The window whose overlay the keyboard is for, whichever one the desktop gives it to.
    fn keys_go_to(&self) -> usize {
        self.owner().unwrap_or(self.active)
    }

    /// Act on what an overlay asked of its window during the call just made into it, and close
    /// if that call finished the capture. Called after every one.
    fn after(&mut self, session: &mut dyn Session, at: usize) {
        let asked = self.asked[at].clone();
        for (timer, every) in asked.timers.take() {
            match every {
                Some(ms) => session.start_timer(timer_id(at, timer), ms),
                None => session.stop_timer(timer_id(at, timer)),
            }
            if timer == Timer::Caret {
                // The caret blinks for as long as text is being typed.
                self.typing = every.is_some();
                session.text_input(self.typing);
            }
        }
        if asked.frame.take() {
            session.request_frame(at);
        }
        if let Some((x, y)) = asked.pointer_to.take() {
            let origin = session.windows()[at].rect;
            session.move_pointer(at, x - origin.x, y - origin.y);
        }
        if self.sidelined(self.over) {
            session.set_cursor(surface::Cursor::Arrow);
        } else if at == self.over {
            session.set_cursor(shape(self.overlays[at].cursor()));
        }
        if asked.save_as.take() {
            self.ask_where_to_save(session, at);
        }
        if let Some(done) = self.overlays[at].take_finished() {
            // The windows go first; the work is done once they're gone.
            self.finished.set(Some(done));
            session.close();
        }
    }

    /// The file chooser, with the overlay still open behind it. The answer comes back as a
    /// [`Note`].
    fn ask_where_to_save(&mut self, session: &mut dyn Session, at: usize) {
        let Some(size) = self.overlays[at].selection_size() else { return };
        if self.choosing.replace(at).is_some() {
            return;
        }
        let parent = session.parent_handle(at);
        if parent.is_none() {
            // A dialog that can't be put in front of the overlay would open behind it.
            session.set_visible(false);
            self.hidden = true;
        }
        super::app::ask_where_to_save(parent.unwrap_or_default(), size, |chosen| send(Note::SaveAs(chosen)));
    }

    fn note(&mut self, session: &mut dyn Session, note: Note) {
        match note {
            Note::Close => session.close(),
            Note::SaveAs(chosen) => {
                let Some(at) = self.choosing.take() else { return };
                if !self.overlays[at].save_as_answer(chosen) {
                    // Back to the capture, as it was.
                    if std::mem::take(&mut self.hidden) {
                        session.set_visible(true);
                        // A window that's been off the screen has nothing in it.
                        for (unshown, overlay) in self.unshown.iter_mut().zip(&self.overlays) {
                            *unshown = vec![overlay.bounds()];
                        }
                    }
                    self.overlays[at].refresh();
                }
                self.after(session, at);
            }
        }
    }

    fn key_down(&mut self, session: &mut dyn Session, sym: u32, code: u32, text: &str) {
        let at = self.keys_go_to();
        self.overlays[at].on_key(key_of(sym, code));
        self.after(session, at);
        // Alt and the logo key with a letter are shortcuts of the desktop's, not typing.
        let mods = session.mods();
        if mods.alt || mods.logo {
            return;
        }
        for ch in text.chars() {
            if self.finished_or_closing() {
                return;
            }
            self.overlays[at].on_char(ch);
            self.after(session, at);
        }
    }

    fn finished_or_closing(&self) -> bool {
        let done = self.finished.take();
        let is = done.is_some();
        self.finished.set(done);
        is
    }
}

impl surface::Handler for Open {
    fn event(&mut self, session: &mut dyn Session, window: usize, event: Event) {
        if self.finished_or_closing() {
            return;
        }
        if matches!(event, Event::PointerMove { .. } | Event::Button { .. } | Event::DoubleClick { .. } | Event::Scroll { .. }) {
            self.over = window;
            if self.sidelined(window) {
                session.set_cursor(surface::Cursor::Arrow);
                return;
            }
        }
        match event {
            Event::PointerMove { x, y } => {
                self.active = window;
                self.overlays[window].on_mouse_move(x, y);
                self.after(session, window);
            }
            Event::PointerLeave => {
                // With one window the pointer has only gone to something drawn over it, and
                // comes back. With more, it's on another monitor now.
                if self.overlays.len() > 1 {
                    self.overlays[window].on_pointer_left();
                    self.after(session, window);
                }
            }
            Event::Button { button: Button::Left, down, x, y } => {
                self.active = window;
                if down { self.overlays[window].on_mouse_down(x, y) } else { self.overlays[window].on_mouse_up(x, y) }
                self.after(session, window);
            }
            Event::Button { button: Button::Right, down: false, .. } => {
                self.overlays[window].on_right_click();
                self.after(session, window);
            }
            Event::Button { .. } => {}
            Event::DoubleClick { x, y } => {
                self.active = window;
                self.overlays[window].on_double_click(x, y);
                self.after(session, window);
            }
            Event::Scroll { up } => {
                self.overlays[window].on_wheel(up);
                self.after(session, window);
            }
            Event::KeyDown { sym, code, text } => self.key_down(session, sym, code, &text),
            Event::KeyUp { .. } => {}
            Event::Text(text) => {
                let at = self.keys_go_to();
                for ch in text.chars() {
                    if self.finished_or_closing() {
                        return;
                    }
                    self.overlays[at].on_char(ch);
                    self.after(session, at);
                }
            }
            Event::Mods(mods) => {
                for asked in &self.asked {
                    asked.mods.set(Mods { shift: mods.shift, ctrl: mods.ctrl, alt: mods.alt });
                }
                // Shift and Ctrl change what a drag does, and turn the highlighter's snapping
                // off and on mid-stroke: show it straight away.
                let at = self.keys_go_to();
                self.overlays[at].on_modifier();
                self.after(session, at);
            }
            Event::Timer(SCRIPT) => self.step_script(session),
            Event::Timer(id) => {
                let (at, timer) = (id as usize / TIMERS.len(), TIMERS[id as usize % TIMERS.len()]);
                if at < self.overlays.len() {
                    self.overlays[at].on_timer(timer);
                    self.after(session, at);
                }
            }
            Event::Frame => {
                self.overlays[window].on_frame();
                self.after(session, window);
            }
            Event::Focus(_) => {}
            Event::Wake => {
                while let Ok(note) = self.inbox.try_recv() {
                    self.note(session, note);
                }
            }
            Event::CloseRequested => {
                self.overlays[window].cancel();
                self.after(session, window);
            }
        }
    }

    /// Paint what the overlays asked to have painted, in the windows that will take a frame.
    fn idle(&mut self, session: &mut dyn Session) {
        for at in 0..self.overlays.len() {
            if !session.ready(at) {
                continue;
            }
            let overlay = &mut self.overlays[at];
            if self.asked[at].paint.take() {
                gather(&mut self.unshown[at], &overlay.paint());
            }
            if self.unshown[at].is_empty() {
                continue;
            }
            // If it isn't taken this time, it's still to be shown.
            if overlay.back().is_some_and(|back| session.show(at, back, &self.unshown[at])) {
                self.unshown[at].clear();
                overlay.painted();
                self.after(session, at);
            }
        }
    }
}

/// A capture driven by a list of made-up events instead of a hand, for trying the overlay in
/// its real window without sending input to the desktop: `PRISM_OVERLAY_SCRIPT` names a file
/// with a step to a line, played into the window the pointer is in as if the desktop had sent
/// them.
///
/// ```text
/// move 400 300        down 400 300        up 900 700       double 500 500
/// right               wheel up            wait 250
/// key Escape          key ctrl+s          type Hello       ime text from an input method
/// answer /tmp/a.png   answer none         (what the file chooser said)
/// ```
struct Script {
    steps: std::vec::IntoIter<String>,
    /// Steps of the timer still to sit out.
    waiting: u32,
}

impl Script {
    fn from_env() -> Option<Script> {
        let text = std::fs::read_to_string(std::env::var_os("PRISM_OVERLAY_SCRIPT")?).ok()?;
        let steps: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string).collect();
        Some(Script { steps: steps.into_iter(), waiting: 5 })
    }
}

impl Open {
    fn step_script(&mut self, session: &mut dyn Session) {
        use surface::Handler as _;
        let Some(script) = &mut self.script else { return };
        if script.waiting > 0 {
            script.waiting -= 1;
            return;
        }
        let Some(step) = script.steps.next() else {
            session.stop_timer(SCRIPT);
            return;
        };
        let window = self.active;
        let mut words = step.split_whitespace();
        let word = words.next().unwrap_or_default();
        let mut number = || words.next().and_then(|w| w.parse::<i32>().ok()).unwrap_or(0);
        match word {
            "move" => self.event(session, window, Event::PointerMove { x: number(), y: number() }),
            "down" | "up" => self.event(session, window, Event::Button { button: Button::Left, down: word == "down", x: number(), y: number() }),
            "double" => self.event(session, window, Event::DoubleClick { x: number(), y: number() }),
            "right" => self.event(session, window, Event::Button { button: Button::Right, down: false, x: 0, y: 0 }),
            "wheel" => self.event(session, window, Event::Scroll { up: step.ends_with("up") }),
            "wait" => {
                if let Some(script) = &mut self.script {
                    script.waiting = (number().max(0) as u32).div_ceil(40);
                }
            }
            "type" => {
                for ch in step["type".len()..].trim_start().chars() {
                    self.event(session, window, Event::KeyDown { sym: xkbcommon::xkb::utf32_to_keysym(ch as u32).raw(), code: 0, text: ch.to_string() });
                }
            }
            "answer" => {
                // The file chooser's answer, without anyone at the chooser.
                let path = step["answer".len()..].trim();
                self.note(session, Note::SaveAs((path != "none").then(|| PathBuf::from(path))));
            }
            "ime" => self.event(session, window, Event::Text(step["ime".len()..].trim_start().to_string())),
            "key" => {
                // "ctrl+shift+z": the held keys, then the key by its xkb name.
                let named = step["key".len()..].trim();
                let mut held = surface::Mods::default();
                let mut name = named;
                for part in named.split('+') {
                    match part {
                        "ctrl" => held.ctrl = true,
                        "shift" => held.shift = true,
                        "alt" => held.alt = true,
                        key => name = key,
                    }
                }
                let sym = xkbcommon::xkb::keysym_from_name(name, xkbcommon::xkb::KEYSYM_CASE_INSENSITIVE).raw();
                let text = match sym {
                    keysyms::KEY_Return => "\r".to_string(),
                    _ if held.ctrl => String::new(),
                    _ if name.chars().count() == 1 => name.to_string(),
                    _ => String::new(),
                };
                self.event(session, window, Event::Mods(held));
                self.event(session, window, Event::KeyDown { sym, code: 0, text });
                self.event(session, window, Event::Mods(surface::Mods::default()));
            }
            other => util::log(&format!("overlay script: no step called {other:?}")),
        }
    }
}

/// An overlay over the picture `base` that no window shows: for pictures of it.
fn offscreen(base: Image, scale: f32, windows: Vec<IRect>) -> Overlay {
    let (w, h) = (base.w, base.h);
    let setup = Setup {
        host: Window { motion: false, asked: None },
        text: PangoText::new(),
        back: vec![0u8; w as usize * h as usize * 4],
        origin: (0, 0),
        size: (w, h),
        base: Some(base),
        monitors: vec![prism_overlay::Monitor { rect: IRect::new(0, 0, w as i32, h as i32), scale }],
        windows,
        mouse: (w as i32 / 3, h as i32 / 3),
    };
    Overlay::offscreen(setup, look::accent(Default::default(), true))
}

/// The picture the scripted overlay is drawn over, and the scale to draw at: the first monitor
/// as it is now. With `PRISM_SELFTEST_BASE` naming a file, the picture is read from it instead:
/// a PNG, or the raw form the Windows app keeps (width and height as two little-endian 32-bit
/// numbers, then the BGRA pixels), so that two systems can draw over the very same picture.
/// `PRISM_SELFTEST_SCALE` sets the scale by hand.
fn selftest_base() -> Option<(Image, f32)> {
    let by_hand = std::env::var("PRISM_SELFTEST_SCALE").ok().and_then(|s| s.parse::<f32>().ok());
    if let Some(path) = std::env::var_os("PRISM_SELFTEST_BASE") {
        let kept = std::fs::read(&path).ok()?;
        let base = if kept.starts_with(b"\x89PNG") {
            capture::decode_png(&kept).ok()?
        } else if kept.len() >= 8 {
            let size = |at: usize| u32::from_le_bytes([kept[at], kept[at + 1], kept[at + 2], kept[at + 3]]);
            Image::from_bgra(size(0), size(4), kept[8..].to_vec())?
        } else {
            return None;
        };
        let scale = by_hand.or_else(|| capture::monitors().first().map(|m| m.scale)).unwrap_or(1.0);
        return Some((base, scale));
    }
    let (monitor, base) = capture::grab_monitors(false).ok()?.into_iter().next()?;
    Some((base, by_hand.unwrap_or(monitor.scale)))
}

/// Render the overlay offscreen in a scripted state and return the frame. Used by
/// `--selftest-render` to check the look without taking over the screen. The scripts are
/// `prism_overlay`'s (see `Overlay::scene`).
pub fn render_offscreen(script: &str) -> Option<Image> {
    let (base, scale) = selftest_base()?;
    let (w, h) = (base.w, base.h);
    let mut ov = offscreen(base, scale, Vec::new());
    ov.scene(script);
    let composing = std::time::Instant::now();
    ov.compose_all();
    // How long a whole-screen frame takes to draw, for checking paint cost.
    if let Some(path) = std::env::var_os("PRISM_COMPOSE_LOG") {
        let _ = std::fs::write(path, format!("compose {:?}\n", composing.elapsed()));
    }
    let mut data = ov.back()?.clone();
    if ov.is_live() {
        // What the compositor would show: the premultiplied frame over the screen.
        for (d, s) in data.chunks_exact_mut(4).zip(ov.screen().data.chunks_exact(4)) {
            let inv = 255 - d[3] as u32;
            for c in 0..3 {
                d[c] = (d[c] as u32 + s[c] as u32 * inv / 255).min(255) as u8;
            }
            d[3] = 255;
        }
    }
    Image::from_bgra(w, h, data)
}
