//! The capture overlay on the Mac.
//!
//! What the overlay shows and does is `prism_overlay`'s, the same on every system. This is the
//! Mac around it: one overlay for each display, each on a [`Surface`] of its own, with the
//! display's pixels as its coordinates.
//!
//! A region stays within one display. Until one is chosen the keyboard follows the pointer from
//! display to display; once one is, that display has the capture to itself and the others only
//! stay dimmed. When any of them finishes or is cancelled, all of them close.
//!
//! Command is the overlay's `ctrl`: the key that copies with C and saves with S.

use super::capture::{self, Display};
use super::surface::{self, Surface};
use super::text::CoreText;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
use prism_core::{IRect, Image};
pub use prism_overlay::{Finished, Mode, Options, Outcome};
use prism_overlay::{Cursor, Host, Key, Mods, Setup, Timer};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The overlay, on one display.
type Overlay = prism_overlay::Overlay<Window>;

const CARET_TIMER: u32 = 1;
const TIP_TIMER: u32 = 2;
const BRUSH_TIMER: u32 = 3;
/// How far two fingers travel on a trackpad for one step of the size, in points. A wheel's
/// notch is one step whatever it reports.
const TRACKPAD_STEP: f32 = 28.0;
/// Where the pointer is taken to be, for a display it isn't on: nowhere near.
const AWAY: i32 = -1_000_000;

fn timer_id(timer: Timer) -> u32 {
    match timer {
        Timer::Caret => CARET_TIMER,
        Timer::Tip => TIP_TIMER,
        Timer::Brush => BRUSH_TIMER,
    }
}

thread_local! {
    /// The modifier keys as the last event had them. Asked of the events rather than of the
    /// keyboard, so that a click is judged by the keys held as it was made.
    static MODS: Cell<surface::Mods> = const { Cell::new(surface::Mods { shift: false, ctrl: false, alt: false, cmd: false }) };
    static OPEN: RefCell<Option<Rc<Session>>> = const { RefCell::new(None) };
}

/// A few pixels of the live screen around the pointer, as last captured.
struct Sample {
    /// Where they're from, in the display's own pixels.
    area: IRect,
    pixels: Image,
}

/// The overlay's window, as the overlay asks things of it.
pub struct Window {
    /// No window at all for an overlay made only for a picture of it.
    surface: Option<Rc<Surface>>,
    display: Display,
    /// Which of the session's displays this is.
    index: usize,
    /// The display, ready to be captured with the overlay's own windows left out. Made when
    /// first needed, once the windows are up.
    ready: RefCell<Option<capture::Ready>>,
    /// Whether the windows are on the screen yet.
    up: Rc<Cell<bool>>,
    /// The live magnifier's pixels: see `grab_around`.
    sample: RefCell<Option<Sample>>,
    /// A capture for the magnifier is on its way.
    sampling: Cell<bool>,
}

impl Window {
    fn new(surface: Option<Rc<Surface>>, display: &Display, index: usize, up: Rc<Cell<bool>>) -> Window {
        Window { surface, display: display.clone(), index, ready: RefCell::new(None), up, sample: RefCell::new(None), sampling: Cell::new(false) }
    }

    /// The display, ready to capture without the overlay in it, or `None` before the windows
    /// are up: there's nothing to leave out yet, and what's made ready then wouldn't leave them
    /// out later.
    fn ready(&self) -> Option<std::cell::Ref<'_, capture::Ready>> {
        if !self.up.get() {
            return None;
        }
        if self.ready.borrow().is_none() {
            *self.ready.borrow_mut() = capture::ready(&self.display).ok();
        }
        std::cell::Ref::filter_map(self.ready.borrow(), |ready| ready.as_ref()).ok()
    }
}

impl Host for Window {
    type Text = CoreText;
    type Back = Vec<u8>;

    fn shown(&self) -> bool {
        self.surface.is_some()
    }

    fn mods(&self) -> Mods {
        let held = MODS.get();
        Mods { shift: held.shift, ctrl: held.cmd, alt: held.alt }
    }

    /// Still, for a picture: it's of where everything ends up.
    fn motion(&self) -> bool {
        self.shown() && !surface::reduce_motion()
    }

    fn request_paint(&self) {
        if let Some(surface) = &self.surface {
            surface.request_paint();
        }
    }

    fn present(&self, back: &Vec<u8>, dirty: &[IRect]) -> bool {
        self.surface.as_ref().is_some_and(|surface| surface.present(back, dirty))
    }

    fn start_timer(&self, timer: Timer, ms: u32) {
        if let Some(surface) = &self.surface {
            surface.start_timer(timer_id(timer), ms);
        }
    }

    fn stop_timer(&self, timer: Timer) {
        if let Some(surface) = &self.surface {
            surface.stop_timer(timer_id(timer));
        }
    }

    /// Frames come a display refresh apart, from a timer, which the run loop gets to only once
    /// input is dealt with. So there's nothing for `wait_for_frame` to wait for.
    fn request_frame(&self) -> bool {
        self.surface.as_ref().is_some_and(|surface| surface.request_frame())
    }

    fn move_pointer(&self, x: i32, y: i32) {
        if let Some(surface) = &self.surface {
            surface.move_pointer(&self.display, x - self.display.pixels.x, y - self.display.pixels.y);
        }
    }

    fn grab_screen(&self, with_pointer: bool) -> Option<Image> {
        self.ready()?.grab(IRect::new(0, 0, self.display.pixels.w, self.display.pixels.h), with_pointer).ok()
    }

    /// Asked for on every move of the pointer, and a capture takes longer than the gap between
    /// two moves. So this never waits for one: it hands back the pixels captured last, and
    /// sends for fresh ones if none are on their way. When they arrive the overlay is told the
    /// pointer is where it is (see `sampled`), which brings it back here for them. The
    /// magnifier is a move behind while the pointer is moving and exact once it rests.
    fn grab_around(&self, area: IRect) -> Option<Image> {
        let local = area.offset(-self.display.pixels.x, -self.display.pixels.y);
        let fresh = self.sample.borrow().as_ref().is_some_and(|sample| sample.area == local);
        if !fresh && !self.sampling.get()
            && let Some(ready) = self.ready()
        {
            self.sampling.set(true);
            let index = self.index;
            ready.grab_later(local, move |pixels| {
                super::util::on_main(move || sampled(index, local, pixels));
            });
        }
        let sample = self.sample.borrow();
        let sample = sample.as_ref()?;
        if sample.pixels.w as i32 == local.w && sample.pixels.h as i32 == local.h {
            return Some(sample.pixels.clone());
        }
        // Captured at the display's edge, where there's less of it: in its place, black beyond.
        let inside = sample.area.intersect(&IRect::new(0, 0, self.display.pixels.w, self.display.pixels.h));
        let mut whole = Image::new(local.w.max(0) as u32, local.h.max(0) as u32);
        prism_core::image::copy_rect(&sample.pixels.data, sample.pixels.w, sample.pixels.bounds(), &mut whole.data, whole.w, inside.x - sample.area.x, inside.y - sample.area.y);
        Some(whole)
    }

    /// The panel opens once the key press that asked for it has returned, so nothing of the
    /// overlay is in use while it's up.
    fn ask_where_to_save(&self) {
        let index = self.index;
        super::util::later(move || save_as(index));
    }
}

/// One display's overlay and the surface it's on.
struct Pane {
    surface: Rc<Surface>,
    /// `None` only while the overlay is being made.
    overlay: RefCell<Option<Overlay>>,
    /// How far a trackpad has scrolled since the last step of the size.
    scrolled: Cell<f32>,
    /// Where the pointer last was on this display.
    pointer: Cell<(i32, i32)>,
}

/// An open capture: every display's overlay.
struct Session {
    panes: Vec<Pane>,
    /// The display a region has been chosen on, which then has the capture to itself.
    owner: Cell<Option<usize>>,
    /// The app that was in front, to hand the keyboard back to.
    before: Option<Retained<NSRunningApplication>>,
    /// What to do with the capture once it's over.
    done: fn(Finished),
}

fn session() -> Option<Rc<Session>> {
    OPEN.with(|open| open.borrow().clone())
}

/// Whether a capture is open.
pub fn is_open() -> bool {
    OPEN.with(|open| open.borrow().is_some())
}

/// Bring the open capture back in front, with the keyboard.
pub fn bring_forward() {
    if let Some(open) = session()
        && let Some(pane) = open.panes.get(open.owner.get().unwrap_or(0))
    {
        pane.surface.show();
    }
}

/// The one monitor each overlay covers. Everything is in device pixels, so the interface is drawn
/// at the display's own scale: 2 on Retina.
fn whole_display(display: &Display) -> Vec<prism_overlay::Monitor> {
    vec![prism_overlay::Monitor { rect: IRect::new(0, 0, display.pixels.w, display.pixels.h), scale: display.scale }]
}

/// The windows a click on `display` can pick, front to back, in its own pixels and clipped to it.
fn windows_on(display: &Display) -> Vec<IRect> {
    let whole = IRect::new(0, 0, display.pixels.w, display.pixels.h);
    capture::windows_on(display).into_iter().map(|w| w.offset(-display.pixels.x, -display.pixels.y).intersect(&whole)).filter(|w| w.w >= 8 && w.h >= 8).collect()
}

/// Capture the screen and open the overlay on every display. `options` is asked once for each.
///
/// With `live` in the options and no region to start from, the screen isn't captured yet: the
/// surfaces are see-through over the running desktop, and each display is captured the moment
/// a region is chosen on it.
pub fn open(options: &dyn Fn() -> Options, done: fn(Finished)) -> Result<(), capture::Error> {
    if is_open() {
        bring_forward();
        return Ok(());
    }
    if !capture::has_permission() {
        return Err(capture::Error::NoPermission);
    }
    let started = std::time::Instant::now();
    let displays = capture::displays();
    let first = options();
    let preset = first.preset;
    let live = first.live && preset.is_none();
    let with_pointer = first.capture_cursor;
    // Every display is captured before any window goes up, so none of them is in another's.
    let mut bases = Vec::with_capacity(displays.len());
    for display in &displays {
        bases.push(if live { None } else { Some(capture::grab_display(display, with_pointer)?) });
    }
    let grabbed = started.elapsed();
    let (px, py) = capture::pointer();
    let under_pointer = displays.iter().position(|d| d.frame.contains(px.floor() as i32, py.floor() as i32)).unwrap_or(0);
    MODS.set(surface::mods_now());
    let up = Rc::new(Cell::new(false));
    let before = NSWorkspace::sharedWorkspace().frontmostApplication().filter(|app| app.processIdentifier() != std::process::id() as i32);
    let mut panes = Vec::with_capacity(displays.len());
    let mut first = Some(first);
    for (index, (display, base)) in displays.iter().zip(bases).enumerate() {
        let made = Surface::open(display, surface::Options { see_through: live, kept_out_of_captures: live }, move |event| handle(index, event));
        let Some(surface) = made.map(Rc::new) else { return Err(capture::Error::Failed("macOS wouldn't make a window.".to_string())) };
        let (w, h) = surface.size();
        let mouse = if index == under_pointer {
            (((px - display.frame.x as f64) * display.scale as f64) as i32, ((py - display.frame.y as f64) * display.scale as f64) as i32)
        } else {
            (AWAY, AWAY)
        };
        let setup = Setup {
            host: Window::new(Some(surface.clone()), display, index, up.clone()),
            text: CoreText::new(),
            back: vec![0u8; w as usize * h as usize * 4],
            origin: (display.pixels.x, display.pixels.y),
            size: (w, h),
            base,
            monitors: whole_display(display),
            windows: windows_on(display),
            mouse,
        };
        let mut opts = first.take().unwrap_or_else(options);
        // The region to start from is on one display. The rest open with nothing chosen.
        opts.preset = preset.filter(|r| capture::display_of(&displays, *r).is_some_and(|d| d.id == display.id));
        // The whole first frame is composed in here, before the window shows, so nothing
        // flashes. Live, it has been handed to the surface already.
        let overlay = Overlay::new(setup, opts);
        if !live && let Some(back) = overlay.back() {
            surface.present(back, &[overlay.bounds()]);
        }
        surface.set_cursor(cursor_of(overlay.cursor()));
        panes.push(Pane { surface, overlay: RefCell::new(Some(overlay)), scrolled: Cell::new(0.0), pointer: Cell::new(mouse) });
    }
    let owner = preset.and_then(|r| capture::display_of(&displays, r)).and_then(|d| displays.iter().position(|other| other.id == d.id));
    let open = Rc::new(Session { panes, owner: Cell::new(owner), before, done });
    OPEN.with(|slot| *slot.borrow_mut() = Some(open.clone()));
    // The display with the keyboard goes up last, so it ends up in front.
    let front = owner.unwrap_or(under_pointer);
    for (index, pane) in open.panes.iter().enumerate() {
        if index != front {
            pane.surface.show();
        }
    }
    if let Some(pane) = open.panes.get(front) {
        pane.surface.show();
        // Opened with a region already chosen, its toolbar fades in from here.
        pane.surface.request_frame();
    }
    up.set(true);
    super::util::log(&format!("overlay: grab {grabbed:?}, visible {:?}, live {live}, {} display(s)", started.elapsed(), open.panes.len()));
    Ok(())
}

fn cursor_of(cursor: Cursor) -> surface::Cursor {
    match cursor {
        Cursor::Arrow => surface::Cursor::Arrow,
        Cursor::Cross => surface::Cursor::Cross,
        Cursor::Hand => surface::Cursor::Hand,
        Cursor::Move => surface::Cursor::Move,
        Cursor::Text => surface::Cursor::Text,
        Cursor::SizeNS => surface::Cursor::ResizeNS,
        Cursor::SizeWE => surface::Cursor::ResizeWE,
        Cursor::SizeNWSE => surface::Cursor::ResizeNWSE,
        Cursor::SizeNESW => surface::Cursor::ResizeNESW,
    }
}

/// A key as the overlay tells keys apart.
fn key_of(key: surface::Key) -> Key {
    match key {
        surface::Key::Escape => Key::Escape,
        surface::Key::Return => Key::Enter,
        surface::Key::Backspace => Key::Backspace,
        surface::Key::Delete => Key::Delete,
        surface::Key::Left => Key::Left,
        surface::Key::Right => Key::Right,
        surface::Key::Up => Key::Up,
        surface::Key::Down => Key::Down,
        surface::Key::Char(c) if c.is_ascii_alphabetic() => Key::Letter(c),
        _ => Key::Other,
    }
}

/// Something happened on display `index`'s surface: hand it to that display's overlay.
fn handle(index: usize, event: surface::Event) {
    use surface::Event;
    let Some(open) = session() else { return };
    let Some(pane) = open.panes.get(index) else { return };
    let owner = open.owner.get();
    // A display that isn't the one with the region takes no part: no clicks, and no keys.
    let sidelined = owner.is_some_and(|owner| owner != index);
    let was = MODS.get();
    match &event {
        Event::LeftDown { mods, .. } | Event::LeftUp { mods, .. } | Event::DoubleClick { mods, .. } | Event::RightDown { mods, .. } | Event::RightUp { mods, .. } => MODS.set(*mods),
        Event::KeyDown { mods, .. } | Event::KeyUp { mods, .. } | Event::ModsChanged(mods) => MODS.set(*mods),
        _ => {}
    }
    // In use already means this came from inside a call into the overlay, which a host must
    // never answer by calling it again.
    let Ok(mut slot) = pane.overlay.try_borrow_mut() else { return };
    let Some(ov) = slot.as_mut() else { return };
    match event {
        Event::Paint => {
            let changed = ov.paint();
            if let Some(back) = ov.back() {
                pane.surface.present(back, &changed);
            }
            ov.painted();
        }
        Event::Frame => ov.on_frame(),
        Event::Timer(CARET_TIMER) => ov.on_timer(Timer::Caret),
        Event::Timer(TIP_TIMER) => ov.on_timer(Timer::Tip),
        Event::Timer(BRUSH_TIMER) => ov.on_timer(Timer::Brush),
        Event::Timer(_) => {}
        _ if sidelined => {
            // A key pressed here belongs to the display with the region: hand the keyboard back.
            if let (Event::KeyDown { .. }, Some(pane)) = (&event, owner.and_then(|owner| open.panes.get(owner))) {
                pane.surface.take_keyboard();
            }
            return;
        }
        Event::PointerMove { x, y } => {
            // The keyboard goes with the pointer until a region is chosen.
            if owner.is_none() {
                pane.surface.take_keyboard();
            }
            pane.pointer.set((x, y));
            ov.on_mouse_move(x, y);
        }
        // Gone to another display: nothing here is under it any more.
        Event::PointerLeft => {
            pane.pointer.set((AWAY, AWAY));
            ov.on_mouse_move(AWAY, AWAY);
        }
        Event::LeftDown { x, y, .. } => ov.on_mouse_down(x, y),
        Event::LeftUp { x, y, .. } => ov.on_mouse_up(x, y),
        Event::DoubleClick { x, y, .. } => ov.on_double_click(x, y),
        Event::RightDown { .. } => {}
        Event::RightUp { .. } => ov.on_right_click(),
        Event::Scroll { dy, precise, .. } => {
            let steps = if precise {
                let travelled = pane.scrolled.get() + dy;
                let steps = (travelled / TRACKPAD_STEP).trunc();
                pane.scrolled.set(travelled - steps * TRACKPAD_STEP);
                steps as i32
            } else {
                dy.signum() as i32
            };
            for _ in 0..steps.abs().min(6) {
                ov.on_wheel(steps > 0);
            }
        }
        Event::KeyDown { key, .. } => {
            ov.on_key(key_of(key));
        }
        Event::KeyUp { .. } => {}
        Event::ModsChanged(now) => {
            // Shift and Command turn highlighter snapping off and on mid-stroke, and change
            // what a drag in the region does: both show straight away.
            if now.shift != was.shift || now.cmd != was.cmd {
                ov.on_modifier();
            }
        }
        Event::Text(text) => {
            for ch in text.chars() {
                ov.on_char(ch);
            }
        }
    }
    pane.surface.set_cursor(cursor_of(ov.cursor()));
    // Input methods only while text is being typed onto the capture. The rest of the time a
    // key is a one-key shortcut, whatever the keyboard is set to type.
    pane.surface.set_text_input(ov.typing());
    let chosen = ov.selection_size().is_some();
    // Whatever that was may have finished the capture. Closing is the last thing done with it.
    if let Some(done) = ov.take_finished() {
        drop(slot);
        close();
        (open.done)(done);
        return;
    }
    drop(slot);
    if chosen && owner.is_none() {
        open.owner.set(Some(index));
        pane.surface.take_keyboard();
    } else if !chosen && owner == Some(index) {
        // Chosen again from nothing: any display may be the one.
        open.owner.set(None);
    }
}

/// Pixels for display `index`'s live magnifier have arrived. They're kept, and the overlay is
/// told the pointer is where it was, which makes it ask for them and draw them.
fn sampled(index: usize, area: IRect, pixels: Option<Image>) {
    let Some(open) = session() else { return };
    let Some(pane) = open.panes.get(index) else { return };
    let (x, y) = pane.pointer.get();
    {
        let Ok(mut slot) = pane.overlay.try_borrow_mut() else { return };
        let Some(ov) = slot.as_mut() else { return };
        ov.host.sampling.set(false);
        let Some(pixels) = pixels else { return };
        *ov.host.sample.borrow_mut() = Some(Sample { area, pixels });
        // Once the screen is captured the magnifier reads from that instead.
        if !ov.is_live() || x == AWAY {
            return;
        }
    }
    handle(index, surface::Event::PointerMove { x, y });
}

/// The capture is over: take every surface off the screen, and give the keyboard back to the
/// app that had it. The overlays themselves are freed once this event has returned to the run
/// loop, since one of them is in the middle of it.
pub fn close() {
    let Some(open) = OPEN.with(|slot| slot.borrow_mut().take()) else { return };
    for pane in &open.panes {
        pane.surface.close();
    }
    if let Some(before) = &open.before {
        before.activateWithOptions(NSApplicationActivationOptions(0));
    }
    super::util::later(move || drop(open));
}

/// The Save As panel, with the overlay still open behind it. Nothing of the overlay is borrowed
/// while the panel is up: it runs the run loop itself, which paints and ticks the overlay, and
/// those need it for themselves. Cancelling goes back to the capture as it was; choosing a
/// place finishes it.
fn save_as(index: usize) {
    let pane_of = |open: &Rc<Session>| open.panes.get(index).map(|pane| pane.surface.clone());
    let Some(open) = session() else { return };
    let Some(surface) = pane_of(&open) else { return };
    let size = open.panes[index].overlay.try_borrow().ok().and_then(|slot| slot.as_ref().and_then(|ov| ov.selection_size()));
    let Some((w, h)) = size else { return };
    let (dir, name) = super::app::save_as_suggestion(w, h);
    let chosen = super::system::save_panel(Some(surface.window()), &dir, &name);
    // The capture may have gone while the panel was up, if Prism was quit: look again.
    let Some(open) = session() else { return };
    let Some(pane) = open.panes.get(index) else { return };
    let answered = {
        let Ok(mut slot) = pane.overlay.try_borrow_mut() else { return };
        let Some(ov) = slot.as_mut() else { return };
        if ov.save_as_answer(chosen) { ov.take_finished() } else { None }
    };
    if let Some(done) = answered {
        close();
        (open.done)(done);
        return;
    }
    // Back to the capture: in front again, and drawn as it was.
    pane.surface.show();
    if let Ok(mut slot) = pane.overlay.try_borrow_mut()
        && let Some(ov) = slot.as_mut()
    {
        ov.refresh();
    }
}

/// An overlay over the picture `base` that no window shows: for pictures of it.
fn offscreen(base: Image, display: &Display) -> Overlay {
    let (w, h) = (base.w, base.h);
    let setup = Setup {
        host: Window::new(None, display, 0, Rc::new(Cell::new(false))),
        text: CoreText::new(),
        back: vec![0u8; w as usize * h as usize * 4],
        origin: (display.pixels.x, display.pixels.y),
        size: (w, h),
        base: Some(base),
        monitors: whole_display(display),
        windows: windows_on(display),
        mouse: (w as i32 / 3, h as i32 / 3),
    };
    Overlay::offscreen(setup, super::system::accent(Default::default(), true))
}

/// The picture a scripted overlay is drawn over: the screen as it is now, or if that can't be
/// captured, a plain picture with enough in it to see where things sit. With
/// `PRISM_SELFTEST_BASE` naming a file, the screen is kept there the first time and read back
/// from then on, so that two runs draw over the very same picture and can be compared.
fn selftest_base(display: &Display) -> Image {
    let (w, h) = (display.pixels.w as u32, display.pixels.h as u32);
    let stand_in = || {
        let mut img = Image::new(w, h);
        for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i as u32 % w) as f32 / w as f32, (i as u32 / w) as f32 / h as f32);
            // A soft grey that gets lighter towards the bottom right, with faint bands.
            let band = if ((i as u32 % w) / 160 + (i as u32 / w) / 160).is_multiple_of(2) { 0.0 } else { 10.0 };
            let v = (70.0 + 110.0 * (x + y) / 2.0 + band) as u8;
            p.copy_from_slice(&[v, v, v, 255]);
        }
        img
    };
    let capture = || capture::grab_display(display, false).unwrap_or_else(|_| stand_in());
    let Some(path) = std::env::var_os("PRISM_SELFTEST_BASE") else { return capture() };
    if let Ok(kept) = std::fs::read(&path)
        && kept.len() >= 8
    {
        let size = |at: usize| u32::from_le_bytes([kept[at], kept[at + 1], kept[at + 2], kept[at + 3]]);
        if let Some(img) = Image::from_bgra(size(0), size(4), kept[8..].to_vec()).filter(|img| img.w == w && img.h == h) {
            return img;
        }
    }
    let base = if std::env::var_os("PRISM_SELFTEST_PLAIN").is_some() { stand_in() } else { capture() };
    let mut kept = Vec::with_capacity(8 + base.data.len());
    kept.extend_from_slice(&base.w.to_le_bytes());
    kept.extend_from_slice(&base.h.to_le_bytes());
    kept.extend_from_slice(&base.data);
    let _ = std::fs::write(&path, kept);
    base
}

/// Render the overlay offscreen in a scripted state and return the frame. Used by
/// `--selftest-render` to check the look without taking over the screen. The scripts are
/// `prism_overlay`'s (see `Overlay::scene`).
pub fn render_offscreen(script: &str) -> Option<Image> {
    let display = capture::display_under_pointer()?;
    let base = selftest_base(&display);
    let (w, h) = (base.w, base.h);
    let mut ov = offscreen(base, &display);
    ov.scene(script);
    let composing = std::time::Instant::now();
    ov.compose_all();
    // How long a whole-screen frame takes to draw, for checking paint cost.
    if let Some(path) = std::env::var_os("PRISM_COMPOSE_LOG") {
        let _ = std::fs::write(path, format!("compose {:?}\n", composing.elapsed()));
    }
    let mut data = ov.back()?.clone();
    if ov.is_live() {
        // What the window server would show: the premultiplied frame over the screen.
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

/// The surface of display `index` in the open capture, for a script to hand events to.
pub fn surface_of(index: usize) -> Option<Rc<Surface>> {
    session().and_then(|open| open.panes.get(index).map(|pane| pane.surface.clone()))
}

/// A copy of the frame display `index`'s overlay has composed, for checking it against what
/// the window shows.
pub fn frame_of(index: usize) -> Option<Image> {
    let open = session()?;
    let pane = open.panes.get(index)?;
    let (w, h) = pane.surface.size();
    let slot = pane.overlay.try_borrow().ok()?;
    Image::from_bgra(w, h, slot.as_ref()?.back()?.clone())
}

/// Whether display `index`'s overlay still has the screen running under it.
pub fn is_live(index: usize) -> Option<bool> {
    let open = session()?;
    let slot = open.panes.get(index)?.overlay.try_borrow().ok()?;
    slot.as_ref().map(|ov| ov.is_live())
}
