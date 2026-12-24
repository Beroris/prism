//! The overlay's windows on Wayland: one to a monitor.
//!
//! Where the compositor has the layer shell (the wlroots family, KDE), each is a surface on its
//! overlay layer, above everything, with the keyboard to itself. Where it hasn't (GNOME), each
//! is an ordinary window made full-screen on its monitor, which GNOME puts above its panel and
//! dock; it comes in with the desktop's own animation for a new window, which an app can't
//! turn off.
//!
//! A window's buffer is the monitor's size in device pixels, and a viewport says how big that
//! is in the compositor's logical units, so a pixel of the buffer is a pixel of the screen at
//! any scale, whole or fractional.

use super::{Button, Clicks, Cursor, Event, Handler, Mods, Options, Scrolling, Session, Timers, Waker, WindowInfo};
use crate::linux::capture::Monitor;
use crate::linux::util::{APP_ID, APP_NAME};
use prism_core::IRect;
use prism_overlay::damage::gather;
use smithay_client_toolkit as sctk;
use std::collections::VecDeque;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sctk::activation::{ActivationHandler, ActivationState, RequestData};
use sctk::compositor::{CompositorHandler, CompositorState, Region};
use sctk::output::{OutputHandler, OutputState};
use sctk::reexports::calloop::{EventLoop, LoopHandle, ping};
use sctk::reexports::calloop_wayland_source::WaylandSource;
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers};
use sctk::seat::pointer::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer};
use sctk::seat::{Capability, SeatHandler, SeatState};
use sctk::shell::WaylandSurface;
use sctk::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure};
use sctk::shell::xdg::XdgShell;
use sctk::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use sctk::shm::{Shm, ShmHandler};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::{wl_buffer, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::wp::text_input::zv3::client::{zwp_text_input_manager_v3::ZwpTextInputManagerV3, zwp_text_input_v3};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::foreign::zv2::client::{zxdg_exported_v2, zxdg_exporter_v2::ZxdgExporterV2};

/// A frame the compositor hasn't answered for this long is taken as shown: it doesn't answer
/// for a window nobody can see.
const FRAME_PATIENCE: Duration = Duration::from_millis(100);
/// With no answer to wait for, frames come no faster than this.
const FRAME_GAP: Duration = Duration::from_millis(8);
/// A window keeps at most this many buffers: one on the screen, one being filled, one spare.
const MAX_BUFFERS: usize = 3;

/// Shared memory the compositor reads a frame from.
struct Buffer {
    wl: wl_buffer::WlBuffer,
    pool: wl_shm_pool::WlShmPool,
    map: *mut u8,
    len: usize,
    /// The compositor is still reading it.
    busy: bool,
    /// The part of it that's behind what the caller last showed.
    stale: Vec<IRect>,
    _memory: OwnedFd,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.wl.destroy();
        self.pool.destroy();
        unsafe {
            let _ = rustix::mm::munmap(self.map.cast(), self.len);
        }
    }
}

struct Win {
    info: WindowInfo,
    /// `_toplevel` or `layer`, whichever of the two the window is. Kept for as long as the window is to stay.
    _toplevel: Option<Window>,
    layer: Option<LayerSurface>,
    surface: wl_surface::WlSurface,
    viewport: Option<WpViewport>,
    exported: Option<zxdg_exported_v2::ZxdgExportedV2>,
    /// The name the file chooser knows the window by, once the compositor has given one.
    handle: Option<String>,
    /// Its size in the compositor's units, as last configured.
    logical: (i32, i32),
    configured: bool,
    /// Nothing is in the window yet, or again since it was last hidden: the next frame has to
    /// be all of it.
    empty: bool,
    buffers: Vec<Buffer>,
    /// When the compositor was last asked to say when a frame is shown, if it hasn't yet.
    frame_asked: Option<Instant>,
    frame_wanted: bool,
    last_frame: Instant,
}

impl Win {
    /// Device pixels to one of the compositor's units, each way.
    fn factor(&self) -> (f64, f64) {
        (self.info.rect.w as f64 / self.logical.0.max(1) as f64, self.info.rect.h as f64 / self.logical.1.max(1) as f64)
    }

    fn waiting_for_frame(&self, now: Instant) -> bool {
        self.frame_asked.is_some_and(|asked| now.duration_since(asked) < FRAME_PATIENCE)
    }
}

struct Wl {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    shm: Shm,
    compositor: CompositorState,
    activation: Option<ActivationState>,
    text_inputs: Option<ZwpTextInputManagerV3>,
    warp: Option<WpPointerWarpV1>,
    conn: Connection,
    qh: QueueHandle<Wl>,
    loop_handle: LoopHandle<'static, Wl>,
    waker: ping::Ping,

    windows: Vec<Win>,
    infos: Vec<WindowInfo>,
    see_through: bool,
    /// The windows are off the screen for a while: see `set_visible`.
    hidden: bool,
    queue: VecDeque<(usize, Event)>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<ThemedPointer>,
    text_input: Option<zwp_text_input_v3::ZwpTextInputV3>,
    /// Whether the input method is wanted, and the window it's in when it's there.
    text_wanted: bool,
    text_in: Option<usize>,
    /// Text the input method has handed over, held until it says that's all.
    text_pending: String,
    mods: Mods,
    /// The window with the keyboard.
    focus: Option<usize>,
    at: Option<(usize, i32, i32)>,
    cursor: Cursor,
    clicks: Clicks,
    scrolling: Scrolling,
    timers: Timers,
    closed: bool,
}

/// Bind a global that sends nothing back, if the compositor has it.
fn bind<I>(globals: &GlobalList, qh: &QueueHandle<Wl>, version: u32) -> Option<I>
where
    I: Proxy + 'static,
    Wl: Dispatch<I, ()>,
{
    globals.bind(qh, 1..=version, ()).ok()
}

pub fn run<H: Handler>(monitors: &[Monitor], options: Options, make: impl FnOnce(&mut dyn Session) -> Option<H>) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("can't reach the Wayland compositor: {e}"))?;
    let (globals, queue) = registry_queue_init::<Wl>(&conn).map_err(|e| format!("the Wayland compositor: {e}"))?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<Wl> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let loop_handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue).insert(loop_handle.clone()).map_err(|e| e.to_string())?;
    let (waker, woken) = ping::make_ping().map_err(|e| e.to_string())?;
    loop_handle.insert_source(woken, |_, _, wl: &mut Wl| wl.queue.push_back((0, Event::Wake))).map_err(|e| e.to_string())?;

    let compositor = CompositorState::bind(&globals, &qh).map_err(|e| format!("the Wayland compositor has no wl_compositor: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("the Wayland compositor has no wl_shm: {e}"))?;
    let layer_shell = LayerShell::bind(&globals, &qh).ok();
    let xdg = if layer_shell.is_none() { Some(XdgShell::bind(&globals, &qh).map_err(|e| format!("the Wayland compositor has no xdg_wm_base: {e}"))?) } else { None };
    let viewporter: Option<WpViewporter> = bind(&globals, &qh, 1);
    let exporter: Option<ZxdgExporterV2> = bind(&globals, &qh, 1);

    let mut wl = Wl {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        shm,
        compositor,
        activation: ActivationState::bind(&globals, &qh).ok(),
        text_inputs: bind(&globals, &qh, 1),
        warp: bind(&globals, &qh, 1),
        conn: conn.clone(),
        qh: qh.clone(),
        loop_handle,
        waker,
        windows: Vec::new(),
        infos: Vec::new(),
        see_through: options.see_through,
        hidden: false,
        queue: VecDeque::new(),
        keyboard: None,
        pointer: None,
        text_input: None,
        text_wanted: false,
        text_in: None,
        text_pending: String::new(),
        mods: Mods::default(),
        focus: None,
        at: None,
        cursor: Cursor::Arrow,
        clicks: Clicks::default(),
        scrolling: Scrolling::default(),
        timers: Timers::default(),
        closed: false,
    };
    // The compositor's monitors and seats. Each answer can lead to another question, so there's
    // no saying how many trips it takes: go on until every monitor has said which it is. A window
    // made before that would go wherever the compositor likes, and two could share a monitor.
    // It's the loop that has to wait: events read by a round trip of the connection's own are
    // not handed to anyone until the next thing arrives.
    let asked = Instant::now();
    loop {
        let known = wl.outputs.outputs().filter_map(|o| wl.outputs.info(&o)).filter(|info| info.name.is_some() || info.logical_position.is_some()).count();
        if known >= monitors.len() || asked.elapsed() > Duration::from_secs(1) {
            break;
        }
        event_loop.dispatch(Duration::from_millis(50), &mut wl).map_err(|e| e.to_string())?;
    }

    for monitor in monitors {
        let output = wl.outputs.outputs().find(|o| {
            wl.outputs.info(o).is_some_and(|info| match &info.name {
                Some(name) if !monitor.name.is_empty() => *name == monitor.name,
                _ => info.logical_position.unwrap_or(info.location) == (monitor.logical.x, monitor.logical.y),
            })
        });
        crate::linux::util::log(&format!("overlay: a window for {monitor:?}, {}", if output.is_some() { "on its monitor" } else { "wherever the compositor puts it" }));
        let surface = wl.compositor.create_surface(&qh);
        let (toplevel, layer) = match (&layer_shell, &xdg) {
            (Some(layers), _) => {
                let layer = layers.create_layer_surface(&qh, surface.clone(), Layer::Overlay, Some("prism"), output.as_ref());
                put_up(&layer);
                (None, Some(layer))
            }
            (None, Some(xdg)) => {
                let window = xdg.create_window(surface.clone(), WindowDecorations::ServerDefault, &qh);
                window.set_title(APP_NAME);
                window.set_app_id(APP_ID);
                window.set_fullscreen(output.as_ref());
                window.commit();
                (Some(window), None)
            }
            (None, None) => unreachable!("one of the two shells was bound above"),
        };
        // Only a window proper can be a dialog's parent.
        let exported = match (&toplevel, &exporter) {
            (Some(_), Some(exporter)) => Some(exporter.export_toplevel(&surface, &qh, wl.windows.len())),
            _ => None,
        };
        if let (Some(token), Some(activation), true) = (&options.token, &wl.activation, wl.windows.is_empty()) {
            activation.activate::<Wl>(&surface, token.clone());
        }
        let info = WindowInfo { rect: monitor.rect, scale: monitor.scale, monitors: vec![prism_overlay::Monitor { rect: IRect::new(0, 0, monitor.rect.w, monitor.rect.h), scale: monitor.scale }] };
        wl.infos.push(info.clone());
        wl.windows.push(Win {
            info,
            _toplevel: toplevel,
            layer,
            viewport: viewporter.as_ref().map(|v| v.get_viewport(&surface, &qh, ())),
            surface,
            exported,
            handle: None,
            logical: (monitor.logical.w, monitor.logical.h),
            configured: false,
            empty: true,
            buffers: Vec::new(),
            frame_asked: None,
            frame_wanted: false,
            last_frame: Instant::now(),
        });
    }

    // Nothing can be shown in a window before the compositor has said how big it is.
    let asked = Instant::now();
    while !wl.windows.iter().all(|w| w.configured) {
        if asked.elapsed() > Duration::from_secs(3) {
            return Err("the Wayland compositor didn't answer for the overlay's window".into());
        }
        event_loop.dispatch(Duration::from_millis(50), &mut wl).map_err(|e| e.to_string())?;
    }
    wl.queue.clear();

    let Some(mut handler) = make(&mut wl) else { return Ok(()) };
    while !wl.closed {
        handler.idle(&mut wl);
        if wl.closed {
            break;
        }
        let _ = conn.flush();
        let now = Instant::now();
        let mut until = wl.timers.next();
        for w in &wl.windows {
            // A frame that's wanted comes when the compositor answers for the last one, or
            // when it has had long enough to.
            let at = match w.frame_asked {
                Some(asked) if w.frame_wanted => Some(asked + FRAME_PATIENCE),
                None if w.frame_wanted => Some(w.last_frame + FRAME_GAP),
                // A frame the handler is holding back until the window is ready.
                Some(asked) => Some(asked + FRAME_PATIENCE),
                None => None,
            };
            until = [until, at].into_iter().flatten().min();
        }
        let wait = until.map(|at| at.saturating_duration_since(now));
        event_loop.dispatch(wait, &mut wl).map_err(|e| format!("the Wayland compositor went away: {e}"))?;
        let now = Instant::now();
        for id in wl.timers.due(now) {
            wl.queue.push_back((0, Event::Timer(id)));
        }
        for i in 0..wl.windows.len() {
            let w = &mut wl.windows[i];
            if w.frame_asked.is_some() && !w.waiting_for_frame(now) {
                w.frame_asked = None;
            }
            if w.frame_wanted && w.frame_asked.is_none() && now >= w.last_frame + FRAME_GAP {
                w.frame_wanted = false;
                w.last_frame = now;
                wl.queue.push_back((i, Event::Frame));
            }
        }
        while let Some((window, event)) = wl.queue.pop_front() {
            handler.event(&mut wl, window, event);
            if wl.closed {
                break;
            }
        }
    }
    drop(handler);
    // Off the screen before this returns: what's next may well be another capture.
    wl.windows.clear();
    wl.pointer = None;
    let _ = conn.roundtrip();
    Ok(())
}

/// Ask for a layer surface over the whole of its monitor, with the keyboard to itself. The
/// compositor answers with its size, and only then can anything be shown in it.
fn put_up(layer: &LayerSurface) {
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    // Over the panels' own space too, not beside it.
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.set_size(0, 0);
    layer.commit();
}

impl Wl {
    fn window_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.windows.iter().position(|w| &w.surface == surface)
    }

    fn configured(&mut self, window: usize, size: (u32, u32)) {
        if self.hidden && self.windows[window].layer.is_some() {
            // Sent before the compositor heard that the window was going.
            return;
        }
        let w = &mut self.windows[window];
        if size.0 > 0 && size.1 > 0 {
            w.logical = (size.0 as i32, size.1 as i32);
        }
        w.configured = true;
        if let Some(viewport) = &w.viewport {
            viewport.set_destination(w.logical.0, w.logical.1);
        } else {
            // No viewport: only a whole-number scale can be said.
            w.surface.set_buffer_scale(w.factor().0.round().max(1.0) as i32);
        }
        if !self.see_through && let Ok(all) = Region::new(&self.compositor) {
            all.add(0, 0, w.logical.0, w.logical.1);
            w.surface.set_opaque_region(Some(all.wl_region()));
        }
    }

    /// A buffer the compositor isn't reading, made if there's room for another.
    fn free_buffer(&mut self, window: usize) -> Option<usize> {
        let w = &mut self.windows[window];
        if let Some(free) = w.buffers.iter().position(|b| !b.busy) {
            return Some(free);
        }
        if w.buffers.len() >= MAX_BUFFERS {
            return None;
        }
        let (width, height) = (w.info.rect.w, w.info.rect.h);
        let len = width as usize * height as usize * 4;
        let memory = rustix::fs::memfd_create("prism-overlay", rustix::fs::MemfdFlags::CLOEXEC).ok()?;
        rustix::fs::ftruncate(&memory, len as u64).ok()?;
        let map = unsafe { rustix::mm::mmap(std::ptr::null_mut(), len, rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE, rustix::mm::MapFlags::SHARED, &memory, 0).ok()? };
        let pool = self.shm.wl_shm().create_pool(memory.as_fd(), len as i32, &self.qh, ());
        let format = if self.see_through { wl_shm::Format::Argb8888 } else { wl_shm::Format::Xrgb8888 };
        let wl = pool.create_buffer(0, width, height, width * 4, format, &self.qh, (window, w.buffers.len()));
        // All of a new buffer is behind.
        w.buffers.push(Buffer { wl, pool, map: map.cast(), len, busy: false, stale: vec![IRect::new(0, 0, width, height)], _memory: memory });
        Some(w.buffers.len() - 1)
    }

    fn key(&mut self, event: KeyEvent) {
        let window = self.focus.unwrap_or(0);
        let text = event.utf8.unwrap_or_default();
        self.queue.push_back((window, Event::KeyDown { sym: event.keysym.raw(), code: event.raw_code, text }));
    }

    /// Tell the input method whether it's wanted in the window it's in.
    fn sync_text_input(&mut self) {
        let Some(input) = &self.text_input else { return };
        if self.text_in.is_none() {
            return;
        }
        if self.text_wanted {
            input.enable();
            input.set_content_type(zwp_text_input_v3::ContentHint::None, zwp_text_input_v3::ContentPurpose::Normal);
        } else {
            input.disable();
        }
        input.commit();
    }

    fn apply_cursor(&self) {
        let Some(pointer) = &self.pointer else { return };
        let icon = match self.cursor {
            Cursor::Arrow => CursorIcon::Default,
            Cursor::Cross => CursorIcon::Crosshair,
            Cursor::Hand => CursorIcon::Pointer,
            Cursor::Text => CursorIcon::Text,
            Cursor::Move => CursorIcon::Move,
            Cursor::SizeNS => CursorIcon::NsResize,
            Cursor::SizeWE => CursorIcon::EwResize,
            Cursor::SizeNWSE => CursorIcon::NwseResize,
            Cursor::SizeNESW => CursorIcon::NeswResize,
        };
        // Fails only while the pointer is in none of the windows, and it's set again on entry.
        let _ = pointer.set_cursor(&self.conn, icon);
    }
}

impl Session for Wl {
    fn windows(&self) -> &[WindowInfo] {
        &self.infos
    }

    fn ready(&self, window: usize) -> bool {
        self.windows.get(window).is_some_and(|w| w.configured && !w.waiting_for_frame(Instant::now()))
    }

    fn show(&mut self, window: usize, pixels: &[u8], dirty: &[IRect]) -> bool {
        let Some(w) = self.windows.get_mut(window) else { return false };
        let (width, height) = (w.info.rect.w, w.info.rect.h);
        if !w.configured || pixels.len() != width as usize * height as usize * 4 {
            return false;
        }
        let whole = IRect::new(0, 0, width, height);
        let dirty = if w.empty { vec![whole] } else { dirty.iter().map(|r| r.intersect(&whole)).filter(|r| !r.is_empty()).collect() };
        // Every buffer is now behind by this much more, whichever is filled.
        for b in &mut w.buffers {
            gather(&mut b.stale, &dirty);
        }
        if dirty.is_empty() {
            return true;
        }
        let Some(free) = self.free_buffer(window) else { return false };
        let w = &mut self.windows[window];
        let b = &mut w.buffers[free];
        for area in std::mem::take(&mut b.stale) {
            // Inside both: each area is inside the window, and both are the window's size.
            unsafe { super::copy_area(pixels.as_ptr(), b.map, width, &area) };
        }
        b.busy = true;
        w.empty = false;
        w.surface.attach(Some(&b.wl), 0, 0);
        // What differs from the frame on the screen is `dirty`; the rest of what was filled
        // only brought this buffer up to date.
        for area in &dirty {
            w.surface.damage_buffer(area.x, area.y, area.w, area.h);
        }
        w.surface.frame(&self.qh, w.surface.clone());
        w.frame_asked = Some(Instant::now());
        w.surface.commit();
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

    fn request_frame(&mut self, window: usize) {
        if let Some(w) = self.windows.get_mut(window) {
            w.frame_wanted = true;
        }
    }

    fn move_pointer(&mut self, window: usize, x: i32, y: i32) {
        let (Some(warp), Some(pointer), Some(w)) = (&self.warp, &self.pointer, self.windows.get(window)) else { return };
        let Some(serial) = pointer.pointer().data::<sctk::seat::pointer::PointerData>().and_then(|d| d.latest_enter_serial()) else { return };
        let (fx, fy) = w.factor();
        warp.warp_pointer(&w.surface, pointer.pointer(), x as f64 / fx, y as f64 / fy, serial);
    }

    fn mods(&self) -> Mods {
        self.mods
    }

    fn pointer(&self) -> Option<(usize, i32, i32)> {
        self.at
    }

    fn text_input(&mut self, on: bool) {
        if self.text_wanted != on {
            self.text_wanted = on;
            self.sync_text_input();
        }
    }

    fn parent_handle(&self, window: usize) -> Option<String> {
        self.windows.get(window).and_then(|w| w.handle.as_ref()).map(|handle| format!("wayland:{handle}"))
    }

    /// Only for layer surfaces, which cover every dialog. They're the windows with no handle
    /// for a dialog to belong to; a window proper has one, and stays where it is.
    fn set_visible(&mut self, visible: bool) {
        if self.hidden != visible {
            return;
        }
        self.hidden = !visible;
        for w in &mut self.windows {
            let Some(layer) = &w.layer else { continue };
            if visible {
                // Taken down, it forgot all it had been asked for.
                put_up(layer);
            } else {
                w.surface.attach(None, 0, 0);
                w.surface.commit();
                w.configured = false;
                w.empty = true;
                w.frame_asked = None;
            }
        }
    }

    fn waker(&self) -> Waker {
        let ping = self.waker.clone();
        Waker(Arc::new(move || ping.ping()))
    }

    fn close(&mut self) {
        self.closed = true;
    }
}

impl CompositorHandler for Wl {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(window) = self.window_of(surface) {
            self.windows[window].frame_asked = None;
        }
    }

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Wl {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for Wl {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if let Some(i) = self.window_of(window.wl_surface()) {
            self.queue.push_back((i, Event::CloseRequested));
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _serial: u32) {
        if let Some(i) = self.window_of(window.wl_surface()) {
            let size = (configure.new_size.0.map_or(0, |v| v.get()), configure.new_size.1.map_or(0, |v| v.get()));
            self.configured(i, size);
        }
    }
}

impl LayerShellHandler for Wl {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(i) = self.window_of(layer.wl_surface()) {
            self.queue.push_back((i, Event::CloseRequested));
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _serial: u32) {
        if let Some(i) = self.window_of(layer.wl_surface()) {
            self.configured(i, configure.new_size);
        }
    }
}

impl ActivationHandler for Wl {
    type RequestData = RequestData;
    fn new_token(&mut self, _token: String, _data: &Self::RequestData) {}
}

impl SeatHandler for Wl {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            let repeat = Box::new(|wl: &mut Wl, _: &wl_keyboard::WlKeyboard, event: KeyEvent| wl.key(event));
            self.keyboard = self.seats.get_keyboard_with_repeat(qh, &seat, None, self.loop_handle.clone(), repeat).ok();
            if self.text_input.is_none() {
                self.text_input = self.text_inputs.as_ref().map(|manager| manager.get_text_input(&seat, qh, ()));
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            let shape = self.compositor.create_surface(qh);
            self.pointer = self.seats.get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), shape, ThemeSpec::default()).ok();
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && let Some(keyboard) = self.keyboard.take() {
            keyboard.release();
        }
        if capability == Capability::Pointer {
            self.pointer = None;
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for Wl {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        if let Some(i) = self.window_of(surface) {
            self.focus = Some(i);
            self.queue.push_back((i, Event::Focus(true)));
        }
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(i) = self.window_of(surface) {
            if self.focus == Some(i) {
                self.focus = None;
            }
            self.queue.push_back((i, Event::Focus(false)));
        }
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key(event);
    }

    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key(event);
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.queue.push_back((self.focus.unwrap_or(0), Event::KeyUp { sym: event.keysym.raw(), code: event.raw_code }));
    }

    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        let mods = Mods { shift: modifiers.shift, ctrl: modifiers.ctrl, alt: modifiers.alt, logo: modifiers.logo };
        if mods != self.mods {
            self.mods = mods;
            self.queue.push_back((self.focus.unwrap_or(0), Event::Mods(mods)));
        }
    }
}

impl PointerHandler for Wl {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let Some(i) = self.window_of(&event.surface) else { continue };
            let (fx, fy) = self.windows[i].factor();
            let (x, y) = ((event.position.0 * fx).floor() as i32, (event.position.1 * fy).floor() as i32);
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    self.at = Some((i, x, y));
                    // A pointer that comes in has whatever shape it had outside.
                    self.apply_cursor();
                    self.queue.push_back((i, Event::PointerMove { x, y }));
                }
                PointerEventKind::Leave { .. } => {
                    if self.at.is_some_and(|(window, ..)| window == i) {
                        self.at = None;
                    }
                    self.queue.push_back((i, Event::PointerLeave));
                }
                PointerEventKind::Motion { .. } => {
                    self.at = Some((i, x, y));
                    // Only the last of a run of moves matters to anyone.
                    match self.queue.back_mut() {
                        Some((window, Event::PointerMove { x: lx, y: ly })) if *window == i => (*lx, *ly) = (x, y),
                        _ => self.queue.push_back((i, Event::PointerMove { x, y })),
                    }
                }
                PointerEventKind::Press { button, .. } | PointerEventKind::Release { button, .. } => {
                    let down = matches!(event.kind, PointerEventKind::Press { .. });
                    let button = match button {
                        BTN_LEFT => Button::Left,
                        BTN_RIGHT => Button::Right,
                        BTN_MIDDLE => Button::Middle,
                        _ => continue,
                    };
                    if down && button == Button::Left && self.clicks.second(Instant::now(), x, y, self.windows[i].info.scale) {
                        self.queue.push_back((i, Event::DoubleClick { x, y }));
                    } else {
                        self.queue.push_back((i, Event::Button { button, down, x, y }));
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    // A wheel says how many steps; a touchpad only how far.
                    let steps = if vertical.value120 != 0 {
                        self.scrolling.steps(vertical.value120 as f64 / 8.0)
                    } else if vertical.discrete != 0 {
                        vertical.discrete
                    } else {
                        self.scrolling.steps(vertical.absolute)
                    };
                    for _ in 0..steps.abs().min(20) {
                        self.queue.push_back((i, Event::Scroll { up: steps < 0 }));
                    }
                }
            }
        }
    }
}

impl ShmHandler for Wl {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Wl {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    sctk::registry_handlers![OutputState, SeatState];
}

sctk::delegate_compositor!(Wl);
sctk::delegate_output!(Wl);
sctk::delegate_shm!(Wl);
sctk::delegate_seat!(Wl);
sctk::delegate_keyboard!(Wl);
sctk::delegate_pointer!(Wl);
sctk::delegate_xdg_shell!(Wl);
sctk::delegate_xdg_window!(Wl);
sctk::delegate_layer!(Wl);
sctk::delegate_activation!(Wl);
sctk::delegate_registry!(Wl);

/// Globals and objects that never send anything.
macro_rules! silent {
    ($($interface:ty),* $(,)?) => {$(
        impl Dispatch<$interface, ()> for Wl {
            fn event(_: &mut Self, _: &$interface, _: <$interface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
silent!(WpViewporter, WpViewport, WpPointerWarpV1, ZwpTextInputManagerV3, ZxdgExporterV2, wl_shm_pool::WlShmPool);

impl Dispatch<wl_buffer::WlBuffer, (usize, usize)> for Wl {
    fn event(wl: &mut Self, _: &wl_buffer::WlBuffer, event: wl_buffer::Event, at: &(usize, usize), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = event
            && let Some(buffer) = wl.windows.get_mut(at.0).and_then(|w| w.buffers.get_mut(at.1))
        {
            buffer.busy = false;
        }
    }
}

impl Dispatch<zxdg_exported_v2::ZxdgExportedV2, usize> for Wl {
    fn event(wl: &mut Self, _: &zxdg_exported_v2::ZxdgExportedV2, event: zxdg_exported_v2::Event, window: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let zxdg_exported_v2::Event::Handle { handle } = event
            && let Some(w) = wl.windows.get_mut(*window)
        {
            w.handle = Some(handle);
        }
    }
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for Wl {
    fn event(wl: &mut Self, _: &zwp_text_input_v3::ZwpTextInputV3, event: zwp_text_input_v3::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                wl.text_in = wl.window_of(&surface);
                wl.sync_text_input();
            }
            zwp_text_input_v3::Event::Leave { .. } => wl.text_in = None,
            zwp_text_input_v3::Event::CommitString { text } => wl.text_pending.push_str(&text.unwrap_or_default()),
            zwp_text_input_v3::Event::Done { .. } => {
                let text = std::mem::take(&mut wl.text_pending);
                if !text.is_empty() {
                    wl.queue.push_back((wl.text_in.or(wl.focus).unwrap_or(0), Event::Text(text)));
                }
            }
            // Text still being put together isn't drawn: it arrives when it's settled.
            _ => {}
        }
    }
}

impl Drop for Win {
    fn drop(&mut self) {
        if let Some(exported) = self.exported.take() {
            exported.destroy();
        }
        if let Some(viewport) = self.viewport.take() {
            viewport.destroy();
        }
        // The window and its surface go after these, as the fields are dropped.
        self.buffers.clear();
    }
}
