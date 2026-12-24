//! The overlay's window on X11: one, over the whole desktop.
//!
//! The window manager is told to leave it alone (override-redirect), so it has no frame, sits
//! above the panels, and comes up with no animation. That also means nobody gives it the
//! keyboard: it takes the keyboard and the pointer for itself while it's up.
//!
//! Its pixels are kept in memory the X server shares where it can (MIT-SHM, on the same
//! machine), so showing a changed rectangle sends no pixels down the connection.
//!
//! Text comes from the keyboard layout and its dead keys (compose). Input methods for scripts
//! that need more than that (XIM, IBus) aren't spoken to here.

use super::{Button, Clicks, Cursor, Event, Handler, Mods, Options, Session, Timers, Waker, WindowInfo};
use crate::linux::capture::{self, Monitor};
use crate::linux::util::APP_NAME;
use prism_core::IRect;
use std::collections::{HashMap, VecDeque};
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, GrabMode, GrabStatus, ImageFormat, KeyButMask, PropMode, StackMode, WindowClass};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use xkbcommon::xkb;

/// Frames asked for come this far apart: X has no word for when the screen has shown one.
const FRAME_GAP: Duration = Duration::from_millis(16);

/// The pointer events the window asks for, on its own and while it holds the pointer.
fn pointer_events() -> EventMask {
    EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION | EventMask::ENTER_WINDOW | EventMask::LEAVE_WINDOW
}

/// The window's pixels, in memory the X server may share.
struct Pixels {
    map: *mut u8,
    len: usize,
    /// The server's name for the memory, if it took it.
    shared: Option<u32>,
    _memory: OwnedFd,
}

impl Drop for Pixels {
    fn drop(&mut self) {
        unsafe {
            let _ = rustix::mm::munmap(self.map.cast(), self.len);
        }
    }
}

/// The keyboard as the session has it laid out.
struct Keyboard {
    state: xkb::State,
    compose: Option<xkb::compose::State>,
}

impl Keyboard {
    fn new(conn: &RustConnection, root: u32) -> Option<Keyboard> {
        // The server says which layout is in use as five names on the root window.
        let names = conn
            .intern_atom(false, b"_XKB_RULES_NAMES")
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|atom| conn.get_property(false, root, atom.atom, AtomEnum::STRING, 0, 1024).ok()?.reply().ok())
            .map(|reply| String::from_utf8_lossy(&reply.value).into_owned())
            .unwrap_or_default();
        let mut names = names.split('\0');
        let mut name = || names.next().unwrap_or("").to_string();
        let (rules, model, layout, variant, options) = (name(), name(), name(), name(), name());
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(&context, &rules, &model, &layout, &variant, Some(options), xkb::KEYMAP_COMPILE_NO_FLAGS)
            // A layout that can't be read: the default one types more than none would.
            .or_else(|| xkb::Keymap::new_from_names(&context, "", "", "", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS))?;
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"].iter().find_map(|var| std::env::var_os(var).filter(|v| !v.is_empty())).unwrap_or_else(|| "C".into());
        let compose = xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS).ok().map(|table| xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS));
        Some(Keyboard { state: xkb::State::new(&keymap), compose })
    }

    /// The key's symbol and what it types, with the keys the event says were held.
    fn read(&mut self, code: u8, held: KeyButMask, down: bool) -> (u32, String) {
        let bits = u16::from(held) as u32;
        // The low eight bits are the modifiers, and bits 13 and 14 the layout in use.
        self.state.update_mask(bits & 0xFF, 0, 0, 0, 0, (bits >> 13) & 3);
        let key = xkb::Keycode::new(code as u32);
        let sym = self.state.key_get_one_sym(key);
        if !down {
            return (sym.raw(), String::new());
        }
        let Some(compose) = &mut self.compose else { return (sym.raw(), self.state.key_get_utf8(key)) };
        compose.feed(sym);
        let text = match compose.status() {
            xkb::compose::Status::Composing => String::new(),
            xkb::compose::Status::Composed => {
                let made = compose.utf8().unwrap_or_default();
                compose.reset();
                made
            }
            xkb::compose::Status::Cancelled => {
                compose.reset();
                String::new()
            }
            xkb::compose::Status::Nothing => self.state.key_get_utf8(key),
        };
        (sym.raw(), text)
    }
}

/// The held keys an event's state says, before the event's own key is counted.
fn mods_of(held: KeyButMask) -> Mods {
    Mods { shift: held.contains(KeyButMask::SHIFT), ctrl: held.contains(KeyButMask::CONTROL), alt: held.contains(KeyButMask::MOD1), logo: held.contains(KeyButMask::MOD4) }
}

/// Count the event's own key, if it's one of the held kind.
// The keys go by xkb's own names, which aren't in capitals.
#[allow(non_upper_case_globals)]
fn with_key(mut mods: Mods, sym: u32, down: bool) -> Mods {
    use xkb::keysyms::*;
    match sym {
        KEY_Shift_L | KEY_Shift_R => mods.shift = down,
        KEY_Control_L | KEY_Control_R => mods.ctrl = down,
        KEY_Alt_L | KEY_Alt_R | KEY_Meta_L | KEY_Meta_R => mods.alt = down,
        KEY_Super_L | KEY_Super_R => mods.logo = down,
        _ => {}
    }
    mods
}

struct X {
    conn: RustConnection,
    screen: usize,
    window: u32,
    gc: u32,
    depth: u8,
    size: (i32, i32),
    infos: Vec<WindowInfo>,
    pixels: Pixels,
    /// Something has been shown, so there's a picture to answer an exposure with.
    drawn: bool,
    mapped: bool,
    /// Taken off the screen for a while, as for a dialog that would open behind it. What's
    /// painted meanwhile is kept and shown when it comes back.
    hidden: bool,
    /// The window that had the keyboard before this one took it, to give it back to.
    focus_before: Option<u32>,
    keyboard: Option<Keyboard>,
    cursors: Option<x11rb::cursor::Handle>,
    loaded: HashMap<Cursor, u32>,
    cursor: Cursor,
    mods: Mods,
    at: Option<(usize, i32, i32)>,
    clicks: Clicks,
    timers: Timers,
    frame_wanted: bool,
    last_frame: Instant,
    queue: VecDeque<Event>,
    wake: Arc<OwnedFd>,
    closed: bool,
}

/// Memory for a window `w` by `h`, offered to the server to share.
fn pixels(conn: &RustConnection, w: i32, h: i32) -> Option<Pixels> {
    let len = w as usize * h as usize * 4;
    let memory = rustix::fs::memfd_create("prism-overlay", rustix::fs::MemfdFlags::CLOEXEC).ok()?;
    rustix::fs::ftruncate(&memory, len as u64).ok()?;
    let map = unsafe { rustix::mm::mmap(std::ptr::null_mut(), len, rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE, rustix::mm::MapFlags::SHARED, &memory, 0).ok()? };
    // Handing memory over needs version 1.2 of the extension and a server on this machine.
    let shared = (|| {
        let version = conn.shm_query_version().ok()?.reply().ok()?;
        if (version.major_version, version.minor_version) < (1, 2) {
            return None;
        }
        let name = conn.generate_id().ok()?;
        let copy = rustix::io::dup(&memory).ok()?;
        conn.shm_attach_fd(name, copy, false).ok()?.check().ok()?;
        Some(name)
    })();
    Some(Pixels { map: map.cast(), len, shared, _memory: memory })
}

pub fn run<H: Handler>(monitors: &[Monitor], options: Options, make: impl FnOnce(&mut dyn Session) -> Option<H>) -> Result<(), String> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| format!("can't reach the X server: {e}"))?;
    let root = conn.setup().roots[screen].clone();
    let all = capture::bounds(monitors);

    // See-through needs a visual with an alpha channel and a compositing manager to use it.
    let alpha_visual = root.allowed_depths.iter().find(|d| d.depth == 32).and_then(|d| d.visuals.iter().find(|v| v.class == xproto::VisualClass::TRUE_COLOR)).map(|v| v.visual_id);
    let composited = conn
        .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|atom| conn.get_selection_owner(atom.atom).ok()?.reply().ok())
        .is_some_and(|owner| owner.owner != x11rb::NONE);
    let see_through = options.see_through && composited && alpha_visual.is_some();
    let (depth, visual) = match alpha_visual {
        Some(visual) if see_through => (32, visual),
        _ => (root.root_depth, root.root_visual),
    };

    let failed = |e: &dyn std::fmt::Display| format!("the X server: {e}");
    let window = conn.generate_id().map_err(|e| failed(&e))?;
    let mut aux = CreateWindowAux::new()
        .override_redirect(1)
        // No background: until the first frame is in, the window shows what was under it.
        .background_pixmap(x11rb::NONE)
        .border_pixel(0)
        .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY | pointer_events());
    if see_through {
        let colormap = conn.generate_id().map_err(|e| failed(&e))?;
        conn.create_colormap(xproto::ColormapAlloc::NONE, colormap, root.root, visual).map_err(|e| failed(&e))?;
        aux = aux.colormap(colormap);
    }
    conn.create_window(depth, window, root.root, all.x as i16, all.y as i16, all.w as u16, all.h as u16, 0, WindowClass::INPUT_OUTPUT, visual, &aux).map_err(|e| failed(&e))?.check().map_err(|e| failed(&e))?;
    let _ = conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, APP_NAME.as_bytes());
    let _ = conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"prism\0Prism\0");
    let gc = conn.generate_id().map_err(|e| failed(&e))?;
    conn.create_gc(gc, window, &CreateGCAux::new().graphics_exposures(0)).map_err(|e| failed(&e))?;
    let pixels = pixels(&conn, all.w, all.h).ok_or("there's no memory for the overlay's picture")?;

    let (wake_read, wake_write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK).map_err(|e| e.to_string())?;
    let at = conn.query_pointer(root.root).ok().and_then(|c| c.reply().ok()).map(|p| (0, p.root_x as i32 - all.x, p.root_y as i32 - all.y));
    let cursors = x11rb::resource_manager::new_from_default(&conn).ok().and_then(|db| x11rb::cursor::Handle::new(&conn, screen, &db).ok()?.reply().ok());
    let info = WindowInfo { rect: all, scale: monitors[0].scale, monitors: monitors.iter().map(|m| prism_overlay::Monitor { rect: m.rect.offset(-all.x, -all.y), scale: m.scale }).collect() };
    let mut x = X {
        keyboard: Keyboard::new(&conn, root.root),
        conn,
        screen,
        window,
        gc,
        depth,
        size: (all.w, all.h),
        infos: vec![info],
        pixels,
        drawn: false,
        mapped: false,
        hidden: false,
        focus_before: None,
        cursors,
        loaded: HashMap::new(),
        cursor: Cursor::Arrow,
        mods: Mods::default(),
        at,
        clicks: Clicks::default(),
        timers: Timers::default(),
        frame_wanted: false,
        last_frame: Instant::now(),
        queue: VecDeque::new(),
        wake: Arc::new(wake_write),
        closed: false,
    };

    let Some(mut handler) = make(&mut x) else {
        let _ = x.conn.destroy_window(x.window);
        let _ = x.conn.flush();
        return Ok(());
    };
    while !x.closed {
        handler.idle(&mut x);
        if x.closed {
            break;
        }
        let _ = x.conn.flush();
        // What the connection has already read comes first: waiting on the socket wouldn't
        // notice it.
        let mut event = x.conn.poll_for_event().map_err(|e| format!("the X server went away: {e}"))?;
        if event.is_none() {
            let now = Instant::now();
            let frame = x.frame_wanted.then(|| x.last_frame + FRAME_GAP);
            let until = [x.timers.next(), frame].into_iter().flatten().min();
            let wait = until.map(|at| {
                let left = at.saturating_duration_since(now);
                rustix::event::Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ }
            });
            let mut fds = [rustix::event::PollFd::new(x.conn.stream(), rustix::event::PollFlags::IN), rustix::event::PollFd::new(&wake_read, rustix::event::PollFlags::IN)];
            let _ = rustix::event::poll(&mut fds, wait.as_ref());
            let woken = !fds[1].revents().is_empty();
            if woken {
                let mut spent = [0u8; 64];
                while rustix::io::read(&wake_read, &mut spent).is_ok_and(|n| n > 0) {}
                x.queue.push_back(Event::Wake);
            }
            event = x.conn.poll_for_event().map_err(|e| format!("the X server went away: {e}"))?;
        }
        while let Some(e) = event {
            x.on_event(e);
            event = x.conn.poll_for_event().map_err(|e| format!("the X server went away: {e}"))?;
        }
        let now = Instant::now();
        for id in x.timers.due(now) {
            x.queue.push_back(Event::Timer(id));
        }
        if x.frame_wanted && now >= x.last_frame + FRAME_GAP {
            x.frame_wanted = false;
            x.last_frame = now;
            x.queue.push_back(Event::Frame);
        }
        while let Some(event) = x.queue.pop_front() {
            handler.event(&mut x, 0, event);
            if x.closed {
                break;
            }
        }
    }
    drop(handler);
    // Off the screen, and the keyboard given back, before this returns.
    x.let_go();
    let _ = x.conn.destroy_window(x.window);
    let _ = x.conn.sync();
    Ok(())
}

impl X {
    /// Put the window on the screen, on top, with the keyboard and the pointer.
    fn map(&mut self) {
        let _ = self.conn.map_window(self.window);
        let _ = self.conn.configure_window(self.window, &xproto::ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        let cursor = self.loaded_cursor(self.cursor);
        // Whatever started the capture may still hold the keyboard for a moment: a shortcut
        // does until its keys are let go.
        for attempt in 0..20 {
            let held = self.conn.grab_keyboard(false, self.window, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC).ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.status == GrabStatus::SUCCESS);
            if held {
                break;
            }
            if attempt == 19 {
                crate::linux::util::log("the overlay couldn't take the keyboard: another app is holding it");
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let _ = self.conn.grab_pointer(false, self.window, pointer_events(), GrabMode::ASYNC, GrabMode::ASYNC, x11rb::NONE, cursor, x11rb::CURRENT_TIME).map(|c| c.reply());
        // Zero and one aren't windows: nothing has the keyboard, or whatever is under the pointer.
        self.focus_before = self.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus).filter(|focus| *focus > 1 && *focus != self.window);
        let _ = self.conn.set_input_focus(xproto::InputFocus::POINTER_ROOT, self.window, x11rb::CURRENT_TIME);
        self.mapped = true;
    }

    /// Give back the keyboard and the pointer, and leave the keyboard with the window that had
    /// it: the window manager doesn't know this one, so it wouldn't. If that window has gone
    /// meanwhile, the server says so and nothing comes of it.
    fn let_go(&mut self) {
        let _ = self.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        if let Some(window) = self.focus_before.take() {
            let _ = self.conn.set_input_focus(xproto::InputFocus::PARENT, window, x11rb::CURRENT_TIME);
        }
    }

    /// Show a rectangle of the kept pixels.
    fn put(&self, r: IRect) {
        let r = r.intersect(&IRect::new(0, 0, self.size.0, self.size.1));
        if r.is_empty() {
            return;
        }
        if let Some(shared) = self.pixels.shared {
            let _ = self.conn.shm_put_image(self.window, self.gc, self.size.0 as u16, self.size.1 as u16, r.x as u16, r.y as u16, r.w as u16, r.h as u16, r.x as i16, r.y as i16, self.depth, ImageFormat::Z_PIXMAP.into(), false, shared, 0);
            return;
        }
        // Down the connection, in as many rows at a time as one request holds.
        let row = r.w as usize * 4;
        let most = (self.conn.maximum_request_bytes().saturating_sub(64) / row).max(1);
        let mut rows = Vec::with_capacity(row * most.min(r.h as usize));
        let mut y = r.y;
        while y < r.bottom() {
            let n = (r.bottom() - y).min(most as i32);
            rows.clear();
            for line in y..y + n {
                let at = (line as usize * self.size.0 as usize + r.x as usize) * 4;
                rows.extend_from_slice(unsafe { std::slice::from_raw_parts(self.pixels.map.add(at), row) });
            }
            let _ = self.conn.put_image(ImageFormat::Z_PIXMAP, self.window, self.gc, r.w as u16, n as u16, r.x as i16, y as i16, 0, self.depth, &rows);
            y += n;
        }
    }

    fn loaded_cursor(&mut self, cursor: Cursor) -> u32 {
        if let Some(id) = self.loaded.get(&cursor) {
            return *id;
        }
        // The name desktops use now, then the one from the old cursor font.
        let names: &[&str] = match cursor {
            Cursor::Arrow => &["default", "left_ptr"],
            Cursor::Cross => &["crosshair"],
            Cursor::Hand => &["pointer", "hand2"],
            Cursor::Text => &["text", "xterm"],
            Cursor::Move => &["move", "fleur"],
            Cursor::SizeNS => &["ns-resize", "sb_v_double_arrow"],
            Cursor::SizeWE => &["ew-resize", "sb_h_double_arrow"],
            Cursor::SizeNWSE => &["nwse-resize", "bd_double_arrow", "bottom_right_corner"],
            Cursor::SizeNESW => &["nesw-resize", "fd_double_arrow", "bottom_left_corner"],
        };
        let id = self.cursors.as_ref().and_then(|handle| names.iter().find_map(|name| handle.load_cursor(&self.conn, name).ok().filter(|id| *id != x11rb::NONE))).unwrap_or(x11rb::NONE);
        self.loaded.insert(cursor, id);
        id
    }

    fn apply_cursor(&mut self) {
        let id = self.loaded_cursor(self.cursor);
        let _ = self.conn.change_window_attributes(self.window, &xproto::ChangeWindowAttributesAux::new().cursor(id));
        if self.mapped {
            let _ = self.conn.change_active_pointer_grab(id, x11rb::CURRENT_TIME, pointer_events());
        }
    }

    fn set_mods(&mut self, mods: Mods) {
        if mods != self.mods {
            self.mods = mods;
            self.queue.push_back(Event::Mods(mods));
        }
    }

    fn on_event(&mut self, event: XEvent) {
        match event {
            XEvent::Expose(e) if self.drawn => self.put(IRect::new(e.x as i32, e.y as i32, e.width as i32, e.height as i32)),
            XEvent::MotionNotify(e) => {
                let (x, y) = (e.event_x as i32, e.event_y as i32);
                self.at = Some((0, x, y));
                self.set_mods(mods_of(e.state));
                // Only the last of a run of moves matters to anyone.
                match self.queue.back_mut() {
                    Some(Event::PointerMove { x: lx, y: ly }) => (*lx, *ly) = (x, y),
                    _ => self.queue.push_back(Event::PointerMove { x, y }),
                }
            }
            XEvent::ButtonPress(e) | XEvent::ButtonRelease(e) => {
                let down = e.response_type & 0x7F == xproto::BUTTON_PRESS_EVENT;
                let (x, y) = (e.event_x as i32, e.event_y as i32);
                self.at = Some((0, x, y));
                self.set_mods(mods_of(e.state));
                let button = match e.detail {
                    1 => Button::Left,
                    2 => Button::Middle,
                    3 => Button::Right,
                    // The wheel is two more buttons, pressed and let go for each step.
                    4 | 5 => {
                        if down {
                            self.queue.push_back(Event::Scroll { up: e.detail == 4 });
                        }
                        return;
                    }
                    _ => return,
                };
                if down && button == Button::Left && self.clicks.second(Instant::now(), x, y, self.infos[0].scale) {
                    self.queue.push_back(Event::DoubleClick { x, y });
                } else {
                    self.queue.push_back(Event::Button { button, down, x, y });
                }
            }
            XEvent::KeyPress(e) | XEvent::KeyRelease(e) => {
                let down = e.response_type & 0x7F == xproto::KEY_PRESS_EVENT;
                let Some(keyboard) = &mut self.keyboard else { return };
                let (sym, text) = keyboard.read(e.detail, e.state, down);
                // X numbers its keys eight above the kernel's.
                let code = (e.detail as u32).saturating_sub(8);
                self.queue.push_back(if down { Event::KeyDown { sym, code, text } } else { Event::KeyUp { sym, code } });
                self.set_mods(with_key(mods_of(e.state), sym, down));
            }
            XEvent::FocusIn(e) | XEvent::FocusOut(e) => {
                // Taking and giving back the keyboard reports itself as focus too.
                if matches!(e.mode, xproto::NotifyMode::NORMAL | xproto::NotifyMode::WHILE_GRABBED) {
                    self.queue.push_back(Event::Focus(e.response_type & 0x7F == xproto::FOCUS_IN_EVENT));
                }
            }
            XEvent::MappingNotify(_) => {
                let root = self.conn.setup().roots[self.screen].root;
                self.keyboard = Keyboard::new(&self.conn, root);
            }
            XEvent::DestroyNotify(e) if e.window == self.window => self.queue.push_back(Event::CloseRequested),
            _ => {}
        }
    }
}

impl Session for X {
    fn windows(&self) -> &[WindowInfo] {
        &self.infos
    }

    fn ready(&self, window: usize) -> bool {
        window == 0
    }

    fn show(&mut self, window: usize, pixels: &[u8], dirty: &[IRect]) -> bool {
        if window != 0 || pixels.len() != self.pixels.len {
            return false;
        }
        let whole = IRect::new(0, 0, self.size.0, self.size.1);
        let dirty: Vec<IRect> = dirty.iter().map(|r| r.intersect(&whole)).filter(|r| !r.is_empty()).collect();
        for area in &dirty {
            // Inside both: each area is inside the window, and both are the window's size.
            unsafe { super::copy_area(pixels.as_ptr(), self.pixels.map, self.size.0, area) };
        }
        self.drawn = true;
        if self.hidden {
            // Kept for when it's shown again.
            return true;
        }
        if !self.mapped {
            self.map();
        }
        dirty.into_iter().for_each(|area| self.put(area));
        true
    }

    fn set_cursor(&mut self, cursor: Cursor) {
        if self.cursor != cursor {
            self.cursor = cursor;
            self.apply_cursor();
        }
    }

    fn start_timer(&mut self, id: u32, ms: u32) {
        self.timers.start(id, ms);
    }

    fn stop_timer(&mut self, id: u32) {
        self.timers.stop(id);
    }

    fn request_frame(&mut self, _window: usize) {
        self.frame_wanted = true;
    }

    fn move_pointer(&mut self, _window: usize, x: i32, y: i32) {
        let _ = self.conn.warp_pointer(x11rb::NONE, self.window, 0, 0, 0, 0, x as i16, y as i16);
    }

    fn mods(&self) -> Mods {
        self.mods
    }

    fn pointer(&self) -> Option<(usize, i32, i32)> {
        self.at
    }

    fn text_input(&mut self, _on: bool) {}

    /// A window the window manager doesn't know can't be a dialog's parent.
    fn parent_handle(&self, _window: usize) -> Option<String> {
        None
    }

    fn set_visible(&mut self, visible: bool) {
        self.hidden = !visible;
        if visible && !self.mapped && self.drawn {
            // The picture comes back with the exposure that follows.
            self.map();
        } else if !visible && self.mapped {
            self.let_go();
            let _ = self.conn.unmap_window(self.window);
            self.mapped = false;
        }
        let _ = self.conn.flush();
    }

    fn waker(&self) -> Waker {
        let pipe = self.wake.clone();
        Waker(Arc::new(move || {
            let _ = rustix::io::write(&*pipe, &[1]);
        }))
    }

    fn close(&mut self) {
        self.closed = true;
    }
}
