//! Screen capture into `prism_core::Image` (BGRA, premultiplied, top-down), and what's on the
//! screen: the monitors, the windows, the pointer.
//!
//! Everything is in one desktop-wide space of device pixels, top-left origin:
//!
//! - On X11 that's the root window's own pixels.
//! - On Wayland a compositor places monitors in logical units, and each monitor has a scale of
//!   its own. Here a monitor's corner is its logical corner times the largest scale of any
//!   monitor, rounded, and its size is its real size in device pixels. With one monitor, or
//!   with every monitor at the same scale, that's the desktop pixel for pixel. With mixed
//!   scales it leaves gaps beside the lower-scaled monitors, and nothing overlaps.
//!
//! X11 is read directly. On Wayland the picture comes from the Screenshot portal: the desktop
//! may ask the user once whether Prism may take screenshots, and it can't say where other
//! windows are or where the pointer is.

use super::portal;
use super::session::{self, Display};
use glib::prelude::*;
use prism_core::{IRect, Image};

/// Why the screen couldn't be captured.
#[derive(Debug)]
pub enum Failure {
    /// Prism was started with no desktop to capture.
    NoDisplay,
    /// The desktop has no portal for taking screenshots.
    NoPortal,
    /// The desktop said no, or couldn't do it.
    Portal(portal::Failure),
    /// Something else, as a sentence.
    Other(String),
}

impl Failure {
    /// What to tell the person who asked for the capture: what's wrong, and what they can do.
    pub fn advice(&self) -> String {
        advise(self, &session::desktops(), &session::desktop_name())
    }
}

fn advise(failure: &Failure, desktops: &[String], name: &str) -> String {
    let on = |desktop: &str| desktops.iter().any(|d| d.eq_ignore_ascii_case(desktop));
    let where_allowed = if on("GNOME") {
        // Where GNOME can ask, Prism has it ask. This is for a copy it doesn't know as Prism.
        "If this keeps happening, quit Prism and start the installed copy from your apps, so that GNOME can ask you.".to_string()
    } else {
        format!("You can allow it where {name} keeps its app permissions.")
    };
    // It starts most of these, and a desktop may give its name in small letters.
    let desktop: String = name.chars().take(1).flat_map(char::to_uppercase).chain(name.chars().skip(1)).collect();
    match failure {
        Failure::NoDisplay => "Prism was started without a desktop. Start it from inside yours.".into(),
        Failure::NoPortal => {
            // Each desktop's own part is a package of its own.
            let part = [("GNOME", "gnome"), ("KDE", "kde"), ("Hyprland", "hyprland"), ("COSMIC", "cosmic"), ("sway", "wlr"), ("labwc", "wlr"), ("wlroots", "wlr")].into_iter().find(|(desktop, _)| on(desktop));
            let part = part.map_or("the part of it made for your desktop".to_string(), |(_, part)| format!("xdg-desktop-portal-{part}"));
            format!("{desktop} takes screenshots for apps through xdg-desktop-portal, and it isn't set up here. Install xdg-desktop-portal and {part}, then sign in again.")
        }
        Failure::Portal(portal::Failure::Declined) => format!("{desktop} was asked, and Prism wasn't allowed to take a screenshot. {where_allowed}"),
        Failure::Portal(portal::Failure::TimedOut) => format!("{desktop} didn't answer. If it's asking whether Prism may take screenshots, answer that and try again."),
        Failure::Portal(portal::Failure::Failed(_)) => format!("{desktop} wouldn't take the picture. If Prism isn't allowed to take screenshots, that's why. {where_allowed}"),
        Failure::Other(why) => format!("{why} Try again in a moment."),
    }
}

/// One monitor.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// The connector's name, such as "eDP-1", where the session says.
    pub name: String,
    /// Where it is in the desktop's pixel space, and its size in device pixels.
    pub rect: IRect,
    /// How much bigger than 96 dots an inch the interface is drawn on it: 1.0, 1.25, 2.0.
    pub scale: f32,
    /// Where the compositor places it, in its own logical units. On X11, the same as `rect`.
    pub logical: IRect,
}

/// The monitors, in the order the session lists them. Empty if there's no display.
pub fn monitors() -> Vec<Monitor> {
    match session::display() {
        Display::Wayland => wayland::monitors(),
        Display::X11 => x11::monitors().unwrap_or_default(),
        Display::None => Vec::new(),
    }
}

/// The rectangle that holds every monitor.
pub fn virtual_screen() -> IRect {
    bounds(&monitors())
}

pub fn bounds(monitors: &[Monitor]) -> IRect {
    monitors.iter().map(|m| m.rect).reduce(|all, m| all.union(&m)).unwrap_or(IRect::new(0, 0, 0, 0))
}

/// The on-screen windows, front to back, as rectangles in the desktop's pixel space. Empty
/// where the session won't say, which is every Wayland session: a compositor doesn't tell one
/// app where another's windows are.
pub fn windows() -> Vec<IRect> {
    match session::display() {
        Display::X11 => x11::windows().unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Whether the session says where windows are, so that clicking one can choose it.
pub fn knows_windows() -> bool {
    session::display() != Display::Wayland
}

const PERMISSIONS: &str = "org.freedesktop.impl.portal.PermissionStore";
const PERMISSIONS_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";

/// What GNOME has on record about Prism taking screenshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Allowed {
    /// It hasn't asked yet. It asks once, and only while the app's own window is in front: any
    /// other time it refuses without asking, and a shortcut is nearly always pressed in another
    /// app. So Prism has to open a window to be asked in.
    NotAsked,
    Yes,
    /// It was turned down. GNOME doesn't ask again by itself, and its Settings only have a
    /// switch for this for sandboxed apps.
    No,
    /// Not GNOME, or it doesn't know this copy as Prism, so its answer is kept elsewhere.
    Unknown,
}

impl Allowed {
    pub fn as_str(self) -> &'static str {
        match self {
            Allowed::NotAsked => "not-asked",
            Allowed::Yes => "yes",
            Allowed::No => "no",
            Allowed::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Allowed {
        [Allowed::NotAsked, Allowed::Yes, Allowed::No].into_iter().find(|known| known.as_str() == s).unwrap_or(Allowed::Unknown)
    }
}

/// For the resident only: it's the one the portals know, and the windows ask it.
pub fn allowed_by_gnome() -> Allowed {
    if session::display() != Display::Wayland || !session::is_desktop("GNOME") || !super::hotkey::known_to_portals() {
        return Allowed::Unknown;
    }
    let Some(bus) = super::dbus::session() else { return Allowed::Unknown };
    let args = ("screenshot", "screenshot").to_variant();
    match super::dbus::call(&bus, PERMISSIONS, PERMISSIONS_PATH, PERMISSIONS, "Lookup", Some(&args), 2000) {
        Ok(found) => recorded_answer(&found.child_value(0), super::util::APP_ID),
        // Nothing is on record for any app until the first has been asked.
        Err(_) if super::dbus::name_has_owner(&bus, PERMISSIONS) => Allowed::NotAsked,
        Err(_) => Allowed::Unknown,
    }
}

/// From the desktop's record of who may take screenshots: the answer for `app`.
fn recorded_answer(record: &glib::Variant, app: &str) -> Allowed {
    let answers: std::collections::HashMap<String, Vec<String>> = record.get().unwrap_or_default();
    match answers.get(app).and_then(|answer| answer.first()).map(String::as_str) {
        Some("yes") => Allowed::Yes,
        Some("no") => Allowed::No,
        _ => Allowed::NotAsked,
    }
}

/// Have the desktop ask whether Prism may take screenshots, by taking one that isn't kept. Only
/// for when the user has chosen to be asked: if they turned Prism down before, that answer is
/// taken off the record first, so that the question comes up again and they decide afresh.
pub fn ask_to_be_allowed() -> Result<(), String> {
    if allowed_by_gnome() == Allowed::No
        && let Some(bus) = super::dbus::session()
    {
        let args = ("screenshot", "screenshot", super::util::APP_ID).to_variant();
        if let Err(e) = super::dbus::call(&bus, PERMISSIONS, PERMISSIONS_PATH, PERMISSIONS, "DeletePermission", Some(&args), 2000) {
            super::util::log(&format!("capture: couldn't have the desktop ask again: {e}"));
        }
    }
    wayland::shot().map(|_| ()).map_err(|why| if allowed_by_gnome() == Allowed::No { TURNED_DOWN.to_string() } else { why.advice() })
}

pub const TURNED_DOWN: &str = "Prism wasn't allowed to take screenshots, so it can't capture. GNOME can ask you again.";

/// Where the pointer is, in the desktop's pixel space. `None` where the session won't say:
/// on Wayland an app only hears about the pointer while it's over one of its own windows.
pub fn pointer() -> Option<(i32, i32)> {
    match session::display() {
        Display::X11 => x11::pointer(),
        _ => None,
    }
}

/// Whether the session says where the pointer is without a window of Prism's under it.
pub fn knows_pointer() -> bool {
    session::display() != Display::Wayland
}

/// The monitor to take when asked for "this screen": the one under the pointer, or the first
/// where the session doesn't say where the pointer is.
pub fn monitor_under_pointer(monitors: &[Monitor]) -> Option<&Monitor> {
    pointer().and_then(|(x, y)| monitors.iter().find(|m| m.rect.contains(x, y))).or_else(|| monitors.first())
}

/// Capture a rectangle of the desktop, with or without the mouse pointer drawn in.
///
/// On Wayland this takes most of a second, and the pointer is never in the picture: the
/// portal doesn't offer it.
pub fn grab(area: IRect, with_pointer: bool) -> Result<Image, Failure> {
    if area.w <= 0 || area.h <= 0 {
        return Err(Failure::Other("There's nothing there to capture.".into()));
    }
    match session::display() {
        Display::Wayland => {
            let monitors = wayland::monitors();
            let shot = wayland::shot()?;
            Ok(wayland::cut(&shot, &monitors, area))
        }
        Display::X11 => x11::grab(area, with_pointer).ok_or_else(unread),
        Display::None => Err(Failure::NoDisplay),
    }
}

/// Capture every monitor at once: each with its own picture, in device pixels. One trip to
/// the portal on Wayland, however many monitors there are.
pub fn grab_monitors(with_pointer: bool) -> Result<Vec<(Monitor, Image)>, Failure> {
    match session::display() {
        Display::Wayland => {
            let monitors = wayland::monitors();
            let shot = wayland::shot()?;
            Ok(monitors.iter().map(|m| (m.clone(), wayland::cut(&shot, &monitors, m.rect))).collect())
        }
        Display::X11 => {
            let monitors = x11::monitors().ok_or_else(unread)?;
            let all = bounds(&monitors);
            let desktop = x11::grab(all, with_pointer).or_else(|| stand_in(all)).ok_or_else(unread)?;
            Ok(monitors.iter().map(|m| (m.clone(), desktop.crop(m.rect.offset(-all.x, -all.y)))).collect())
        }
        Display::None => Err(Failure::NoDisplay),
    }
}

fn unread() -> Failure {
    Failure::Other("The X server wouldn't hand over the picture.".into())
}

/// A made-up picture of the desktop, when `PRISM_STAND_IN_CAPTURE` is set and the X server
/// won't give a real one: for trying the X11 windows under XWayland, whose root window has
/// nothing of the screen in it.
fn stand_in(all: IRect) -> Option<Image> {
    std::env::var_os("PRISM_STAND_IN_CAPTURE")?;
    let mut picture = Image::new(all.w as u32, all.h as u32);
    for (at, px) in picture.data.chunks_exact_mut(4).enumerate() {
        let (x, y) = (at as u32 % picture.w, at as u32 / picture.w);
        let squares = if (x / 64 + y / 64) % 2 == 0 { 52 } else { 64 };
        px.copy_from_slice(&[squares + 24, squares + 8, squares, 255]);
    }
    Some(picture)
}

/// A PNG file's pixels as an `Image`.
pub fn decode_png(bytes: &[u8]) -> Result<Image, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or("the picture is too big")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let n = info.width as usize * info.height as usize;
    let mut data = Vec::with_capacity(n * 4);
    match info.color_type {
        png::ColorType::Rgb => buf[..n * 3].chunks_exact(3).for_each(|p| data.extend_from_slice(&[p[2], p[1], p[0], 255])),
        png::ColorType::Rgba => buf[..n * 4].chunks_exact(4).for_each(|p| {
            let a = p[3] as u32;
            let pre = |v: u8| ((v as u32 * a + 127) / 255) as u8;
            data.extend_from_slice(&[pre(p[2]), pre(p[1]), pre(p[0]), p[3]]);
        }),
        png::ColorType::Grayscale => buf[..n].iter().for_each(|v| data.extend_from_slice(&[*v, *v, *v, 255])),
        png::ColorType::GrayscaleAlpha => buf[..n * 2].chunks_exact(2).for_each(|p| {
            let v = ((p[0] as u32 * p[1] as u32 + 127) / 255) as u8;
            data.extend_from_slice(&[v, v, v, p[1]]);
        }),
        png::ColorType::Indexed => return Err("the picture's colours couldn't be read".into()),
    }
    Image::from_bgra(info.width, info.height, data).ok_or_else(|| "the picture is empty".into())
}

mod wayland {
    use super::{Failure, Monitor};
    use crate::linux::{dbus, portal, util};
    use gio::prelude::*;
    use prism_core::{IRect, Image};
    use std::time::Duration;
    use wayland_client::protocol::{wl_output, wl_registry};
    use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
    use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

    #[derive(Default)]
    struct Output {
        global: u32,
        name: String,
        /// The mode in use, in device pixels, before any rotation.
        mode: (i32, i32),
        sideways: bool,
        place: (i32, i32),
        whole_scale: i32,
        logical_place: Option<(i32, i32)>,
        logical_size: Option<(i32, i32)>,
    }

    #[derive(Default)]
    struct Probe {
        outputs: Vec<(wl_output::WlOutput, Output)>,
        manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
        fn event(state: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_registry::Event::Global { name, interface, version } = event {
                match interface.as_str() {
                    "wl_output" => {
                        let output = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, name);
                        state.outputs.push((output, Output { global: name, whole_scale: 1, ..Output::default() }));
                    }
                    "zxdg_output_manager_v1" => state.manager = Some(registry.bind(name, version.min(3), qh, ())),
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_output::WlOutput, u32> for Probe {
        fn event(state: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, global: &u32, _: &Connection, _: &QueueHandle<Self>) {
            let Some((_, output)) = state.outputs.iter_mut().find(|(_, o)| o.global == *global) else { return };
            match event {
                wl_output::Event::Geometry { x, y, transform, .. } => {
                    output.place = (x, y);
                    output.sideways = matches!(transform, WEnum::Value(wl_output::Transform::_90 | wl_output::Transform::_270 | wl_output::Transform::Flipped90 | wl_output::Transform::Flipped270));
                }
                wl_output::Event::Mode { flags: WEnum::Value(flags), width, height, .. } if flags.contains(wl_output::Mode::Current) => output.mode = (width, height),
                wl_output::Event::Scale { factor } => output.whole_scale = factor.max(1),
                wl_output::Event::Name { name } => output.name = name,
                _ => {}
            }
        }
    }

    impl Dispatch<zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for Probe {
        fn event(_: &mut Self, _: &zxdg_output_manager_v1::ZxdgOutputManagerV1, _: zxdg_output_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for Probe {
        fn event(state: &mut Self, _: &zxdg_output_v1::ZxdgOutputV1, event: zxdg_output_v1::Event, global: &u32, _: &Connection, _: &QueueHandle<Self>) {
            let Some((_, output)) = state.outputs.iter_mut().find(|(_, o)| o.global == *global) else { return };
            match event {
                zxdg_output_v1::Event::LogicalPosition { x, y } => output.logical_place = Some((x, y)),
                zxdg_output_v1::Event::LogicalSize { width, height } => output.logical_size = Some((width, height)),
                _ => {}
            }
        }
    }

    /// Ask the compositor for its monitors: a connection of this call's own, two round trips.
    pub fn monitors() -> Vec<Monitor> {
        let Ok(connection) = Connection::connect_to_env() else { return Vec::new() };
        let mut queue = connection.new_event_queue::<Probe>();
        let qh = queue.handle();
        let _registry = connection.display().get_registry(&qh, ());
        let mut probe = Probe::default();
        if queue.roundtrip(&mut probe).is_err() {
            return Vec::new();
        }
        if let Some(manager) = &probe.manager {
            for (output, facts) in &probe.outputs {
                manager.get_xdg_output(output, &qh, facts.global);
            }
        }
        if queue.roundtrip(&mut probe).is_err() {
            return Vec::new();
        }
        let found: Vec<Found> = probe
            .outputs
            .iter()
            .filter(|(_, o)| o.mode.0 > 0 && o.mode.1 > 0)
            .map(|(_, o)| {
                let size = if o.sideways { (o.mode.1, o.mode.0) } else { o.mode };
                // Without the logical size there's only the whole-number scale to go by.
                let logical_size = o.logical_size.filter(|s| s.0 > 0 && s.1 > 0).unwrap_or((size.0 / o.whole_scale, size.1 / o.whole_scale));
                Found { name: o.name.clone(), size, logical: IRect::new(o.logical_place.unwrap_or(o.place).0, o.logical_place.unwrap_or(o.place).1, logical_size.0, logical_size.1) }
            })
            .collect();
        place(&found)
    }

    /// A monitor as the compositor describes it.
    pub struct Found {
        pub name: String,
        /// Device pixels.
        pub size: (i32, i32),
        pub logical: IRect,
    }

    /// Put the monitors into the desktop's pixel space (see the module's notes).
    pub fn place(found: &[Found]) -> Vec<Monitor> {
        let scale_of = |f: &Found| snap(f.size.0 as f32 / f.logical.w.max(1) as f32);
        let largest = found.iter().map(scale_of).fold(1.0f32, f32::max);
        found
            .iter()
            .map(|f| Monitor {
                name: f.name.clone(),
                rect: IRect::new((f.logical.x as f32 * largest).round() as i32, (f.logical.y as f32 * largest).round() as i32, f.size.0, f.size.1),
                scale: scale_of(f),
                logical: f.logical,
            })
            .collect()
    }

    /// A scale worked out from two whole sizes is a hair off: 1.3333 for 4/3, 1.2493 for 1.25.
    /// Compositors set scales in steps of 1/120, so take the nearest of those.
    fn snap(scale: f32) -> f32 {
        ((scale * 120.0).round() / 120.0).max(0.25)
    }

    /// The whole desktop, from the Screenshot portal. The portal writes a file, which is read
    /// and then removed: Prism decides where captures are kept, not the portal.
    pub fn shot() -> Result<Image, Failure> {
        const PORTAL: &str = "org.freedesktop.portal.Screenshot";
        let options = |token: &str| {
            glib::Variant::tuple_from_iter([
                "".to_variant(),
                dbus::dict(&[("handle_token", token.to_variant()), ("interactive", false.to_variant()), ("modal", false.to_variant())]),
            ])
        };
        // Long enough for someone to read and answer the desktop's question the first time.
        let results = portal::request_and_wait(PORTAL, "Screenshot", options, Duration::from_secs(90)).map_err(|e| {
            util::log(&format!("capture: the screenshot portal: {e}"));
            // A desktop with no portal for this says so in words that differ from one to the next.
            let there = dbus::session().and_then(|bus| portal::version(&bus, PORTAL)).is_some();
            if matches!(e, portal::Failure::Failed(_)) && !there { Failure::NoPortal } else { Failure::Portal(e) }
        })?;
        let unusable = |why: String| {
            util::log(&format!("capture: {why}"));
            Failure::Other("The desktop's picture of the screen couldn't be read.".into())
        };
        let uri = results.lookup::<String>("uri").ok().flatten().ok_or_else(|| unusable("the screenshot portal gave no picture".into()))?;
        let path = gio::File::for_uri(&uri).path().ok_or_else(|| unusable("the screenshot portal's picture isn't a file".into()))?;
        let bytes = std::fs::read(&path).map_err(|e| unusable(format!("can't read {}: {e}", path.display())));
        let _ = std::fs::remove_file(&path);
        super::decode_png(&bytes?).map_err(unusable)
    }

    /// Cut `area` of the desktop's pixel space out of the portal's picture of the whole
    /// desktop. The picture is the compositor's logical layout drawn at one scale, so each
    /// monitor's part of it is found from its logical place, and brought to the monitor's own
    /// pixels if the picture was drawn at another scale.
    pub fn cut(shot: &Image, monitors: &[Monitor], area: IRect) -> Image {
        let mut out = Image::new(area.w.max(0) as u32, area.h.max(0) as u32);
        out.data.chunks_exact_mut(4).for_each(|px| px[3] = 255);
        let Some(all) = monitors.iter().map(|m| m.logical).reduce(|all, m| all.union(&m)) else { return out };
        // How many of the picture's pixels there are to a logical unit.
        let (fx, fy) = (shot.w as f64 / all.w.max(1) as f64, shot.h as f64 / all.h.max(1) as f64);
        for m in monitors {
            let part = area.intersect(&m.rect);
            if part.w <= 0 || part.h <= 0 {
                continue;
            }
            let (left, top) = (((m.logical.x - all.x) as f64 * fx).round() as i32, ((m.logical.y - all.y) as f64 * fy).round() as i32);
            // The picture's pixels to one of the monitor's.
            let (sx, sy) = (m.logical.w as f64 * fx / m.rect.w as f64, m.logical.h as f64 * fy / m.rect.h as f64);
            if (sx - 1.0).abs() < 1e-3 && (sy - 1.0).abs() < 1e-3 {
                let from = IRect::new(left + part.x - m.rect.x, top + part.y - m.rect.y, part.w, part.h);
                prism_core::image::copy_rect(&shot.data, shot.w, from, &mut out.data, out.w, part.x - area.x, part.y - area.y);
                continue;
            }
            for y in 0..part.h {
                let from_y = (top + (((part.y - m.rect.y + y) as f64 + 0.5) * sy) as i32).clamp(0, shot.h as i32 - 1) as usize;
                for x in 0..part.w {
                    let from_x = (left + (((part.x - m.rect.x + x) as f64 + 0.5) * sx) as i32).clamp(0, shot.w as i32 - 1) as usize;
                    let (from, to) = ((from_y * shot.w as usize + from_x) * 4, ((part.y - area.y + y) as usize * out.w as usize + (part.x - area.x + x) as usize) * 4);
                    out.data[to..to + 4].copy_from_slice(&shot.data[from..from + 4]);
                }
            }
        }
        out
    }
}

pub mod x11 {
    use super::Monitor;
    use prism_core::{IRect, Image};
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xfixes::ConnectionExt as _;
    use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder, MapState};
    use x11rb::rust_connection::RustConnection;

    fn connect() -> Option<(RustConnection, usize)> {
        x11rb::connect(None).ok()
    }

    fn atom(conn: &RustConnection, name: &str) -> Option<u32> {
        Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
    }

    fn cardinals(conn: &RustConnection, window: u32, property: u32) -> Option<Vec<u32>> {
        let reply = conn.get_property(false, window, property, AtomEnum::ANY, 0, 4096).ok()?.reply().ok()?;
        Some(reply.value32()?.collect())
    }

    /// The interface scale on X11 is one number for the whole desktop: the font DPI the
    /// desktop sets, over 96.
    pub fn scale(conn: &RustConnection) -> f32 {
        let dpi = x11rb::resource_manager::new_from_default(conn).ok().and_then(|db| db.get_value::<f64>("Xft.dpi", "").ok().flatten()).unwrap_or(96.0);
        ((dpi / 96.0) as f32).clamp(0.5, 8.0)
    }

    pub fn monitors() -> Option<Vec<Monitor>> {
        let (conn, screen) = connect()?;
        let root = &conn.setup().roots[screen];
        let scale = scale(&conn);
        let mut found: Vec<Monitor> = conn
            .randr_get_monitors(root.root, true)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| {
                // The primary monitor first.
                let mut all = reply.monitors;
                all.sort_by_key(|m| !m.primary);
                all.iter()
                    .filter(|m| m.width > 0 && m.height > 0)
                    .map(|m| {
                        let name = conn.get_atom_name(m.name).ok().and_then(|c| c.reply().ok()).map(|r| String::from_utf8_lossy(&r.name).into_owned()).unwrap_or_default();
                        let rect = IRect::new(m.x as i32, m.y as i32, m.width as i32, m.height as i32);
                        Monitor { name, rect, scale, logical: rect }
                    })
                    .collect()
            })
            .unwrap_or_default();
        if found.is_empty() {
            // No RandR: the whole screen is the one monitor.
            let rect = IRect::new(0, 0, root.width_in_pixels as i32, root.height_in_pixels as i32);
            found.push(Monitor { name: String::new(), rect, scale, logical: rect });
        }
        Some(found)
    }

    pub fn pointer() -> Option<(i32, i32)> {
        let (conn, screen) = connect()?;
        let reply = conn.query_pointer(conn.setup().roots[screen].root).ok()?.reply().ok()?;
        Some((reply.root_x as i32, reply.root_y as i32))
    }

    /// Read a rectangle of the root window, which is the screen as it's shown.
    pub fn grab(area: IRect, with_pointer: bool) -> Option<Image> {
        let (conn, screen) = connect()?;
        grab_on(&conn, screen, area, with_pointer)
    }

    pub fn grab_on(conn: &RustConnection, screen: usize, area: IRect, with_pointer: bool) -> Option<Image> {
        let setup = conn.setup();
        let root = &setup.roots[screen];
        // What's asked for outside the screen stays black: the server refuses to read there.
        let on_screen = area.intersect(&IRect::new(0, 0, root.width_in_pixels as i32, root.height_in_pixels as i32));
        let mut out = Image::new(area.w as u32, area.h as u32);
        out.data.chunks_exact_mut(4).for_each(|px| px[3] = 255);
        if on_screen.w <= 0 || on_screen.h <= 0 {
            return Some(out);
        }
        let reply = conn.get_image(ImageFormat::Z_PIXMAP, root.root, on_screen.x as i16, on_screen.y as i16, on_screen.w as u16, on_screen.h as u16, !0).ok()?.reply().ok()?;
        let bits = setup.pixmap_formats.iter().find(|f| f.depth == reply.depth).map(|f| f.bits_per_pixel)?;
        if bits != 32 || setup.image_byte_order != ImageOrder::LSB_FIRST || reply.data.len() < on_screen.w as usize * on_screen.h as usize * 4 {
            crate::linux::util::log(&format!("capture: this screen's pixel format isn't one Prism reads ({bits} bits a pixel, depth {})", reply.depth));
            return None;
        }
        let row = on_screen.w as usize * 4;
        for y in 0..on_screen.h as usize {
            let to = ((on_screen.y - area.y) as usize + y) * out.w as usize * 4 + (on_screen.x - area.x) as usize * 4;
            out.data[to..to + row].copy_from_slice(&reply.data[y * row..(y + 1) * row]);
        }
        // The fourth byte of a pixel is whatever the server left there.
        out.data.chunks_exact_mut(4).for_each(|px| px[3] = 255);
        if with_pointer {
            draw_pointer(conn, &mut out, area);
        }
        Some(out)
    }

    /// Draw the pointer as it is now into a capture of `area`.
    fn draw_pointer(conn: &RustConnection, out: &mut Image, area: IRect) {
        if conn.xfixes_query_version(4, 0).ok().and_then(|c| c.reply().ok()).is_none() {
            return;
        }
        let Some(cursor) = conn.xfixes_get_cursor_image().ok().and_then(|c| c.reply().ok()) else { return };
        let (left, top) = (cursor.x as i32 - cursor.xhot as i32 - area.x, cursor.y as i32 - cursor.yhot as i32 - area.y);
        for cy in 0..cursor.height as i32 {
            for cx in 0..cursor.width as i32 {
                let (x, y) = (left + cx, top + cy);
                if x < 0 || y < 0 || x >= out.w as i32 || y >= out.h as i32 {
                    continue;
                }
                // Premultiplied ARGB, one pixel to a 32-bit number.
                let Some(argb) = cursor.cursor_image.get((cy * cursor.width as i32 + cx) as usize).copied() else { continue };
                let inv = 255 - (argb >> 24);
                let at = (y as usize * out.w as usize + x as usize) * 4;
                for c in 0..3 {
                    let over = (argb >> (8 * c)) & 0xFF;
                    out.data[at + c] = (over + out.data[at + c] as u32 * inv / 255).min(255) as u8;
                }
            }
        }
    }

    /// The windows on this workspace that are showing, front to back, each with its frame and
    /// without the shadow a window draws round itself.
    pub fn windows() -> Option<Vec<IRect>> {
        let (conn, screen) = connect()?;
        let root = conn.setup().roots[screen].root;
        let stacking = cardinals(&conn, root, atom(&conn, "_NET_CLIENT_LIST_STACKING")?)?;
        let current = atom(&conn, "_NET_CURRENT_DESKTOP").and_then(|a| cardinals(&conn, root, a)).and_then(|v| v.first().copied());
        let (desktop, state, hidden, kind, kind_desktop, frame, shadow) = (
            atom(&conn, "_NET_WM_DESKTOP")?,
            atom(&conn, "_NET_WM_STATE")?,
            atom(&conn, "_NET_WM_STATE_HIDDEN")?,
            atom(&conn, "_NET_WM_WINDOW_TYPE")?,
            atom(&conn, "_NET_WM_WINDOW_TYPE_DESKTOP")?,
            atom(&conn, "_NET_FRAME_EXTENTS")?,
            atom(&conn, "_GTK_FRAME_EXTENTS")?,
        );
        let mut found = Vec::new();
        // The list runs back to front.
        for window in stacking.into_iter().rev() {
            let showing = conn.get_window_attributes(window).ok().and_then(|c| c.reply().ok()).is_some_and(|a| a.map_state == MapState::VIEWABLE);
            if !showing || cardinals(&conn, window, state).is_some_and(|s| s.contains(&hidden)) || cardinals(&conn, window, kind).is_some_and(|k| k.contains(&kind_desktop)) {
                continue;
            }
            // On another workspace, unless it's on all of them.
            let on = cardinals(&conn, window, desktop).and_then(|d| d.first().copied());
            if let (Some(on), Some(current)) = (on, current)
                && on != current
                && on != u32::MAX
            {
                continue;
            }
            let Some(size) = conn.get_geometry(window).ok().and_then(|c| c.reply().ok()) else { continue };
            let Some(place) = conn.translate_coordinates(window, root, 0, 0).ok().and_then(|c| c.reply().ok()) else { continue };
            let mut rect = IRect::new(place.dst_x as i32, place.dst_y as i32, size.width as i32, size.height as i32);
            // Left, right, top, bottom. A frame the window manager added is outside the
            // window; a shadow the app draws itself is inside it.
            if let Some(f) = cardinals(&conn, window, frame).filter(|f| f.len() == 4) {
                rect = IRect::from_ltrb(rect.x - f[0] as i32, rect.y - f[2] as i32, rect.right() + f[1] as i32, rect.bottom() + f[3] as i32);
            }
            if let Some(s) = cardinals(&conn, window, shadow).filter(|s| s.len() == 4) {
                rect = IRect::from_ltrb(rect.x + s[0] as i32, rect.y + s[2] as i32, rect.right() - s[1] as i32, rect.bottom() - s[3] as i32);
            }
            if rect.w > 0 && rect.h > 0 {
                found.push(rect);
            }
        }
        let _ = xproto::get_input_focus(&conn);
        Some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(name: &str, size: (i32, i32), logical: IRect) -> wayland::Found {
        wayland::Found { name: name.into(), size, logical }
    }

    #[test]
    fn a_capture_that_fails_says_what_to_do_about_it() {
        let sway = ["sway".to_string()];
        let says = advise(&Failure::NoPortal, &sway, "sway");
        assert!(says.starts_with("Sway ") && says.contains("xdg-desktop-portal-wlr"), "{says}");
        let gnome = ["ubuntu".to_string(), "GNOME".to_string()];
        assert!(advise(&Failure::NoPortal, &gnome, "GNOME").contains("xdg-desktop-portal-gnome"));
        assert!(advise(&Failure::Portal(portal::Failure::Declined), &gnome, "GNOME").contains("GNOME can ask you"));
        let nobody = advise(&Failure::Portal(portal::Failure::Declined), &[], "this desktop");
        assert!(nobody.starts_with("This desktop was asked") && nobody.contains("where this desktop keeps"), "{nobody}");
        assert!(advise(&Failure::Portal(portal::Failure::TimedOut), &sway, "sway").contains("didn't answer"));
    }

    #[test]
    fn one_monitor_is_the_desktop_pixel_for_pixel() {
        let placed = wayland::place(&[found("eDP-1", (3072, 1920), IRect::new(0, 0, 2304, 1440))]);
        assert_eq!(placed[0].rect, IRect::new(0, 0, 3072, 1920));
        assert!((placed[0].scale - 4.0 / 3.0).abs() < 0.01, "{}", placed[0].scale);
    }

    #[test]
    fn monitors_at_different_scales_never_overlap() {
        // A 4K monitor at 200% to the left of a plain one, and the other way round.
        for (a, b) in [
            (found("A", (3840, 2160), IRect::new(0, 0, 1920, 1080)), found("B", (1920, 1080), IRect::new(1920, 0, 1920, 1080))),
            (found("A", (1920, 1080), IRect::new(0, 0, 1920, 1080)), found("B", (3840, 2160), IRect::new(1920, 0, 1920, 1080))),
        ] {
            let placed = wayland::place(&[a, b]);
            let both = placed[0].rect.intersect(&placed[1].rect);
            assert!(both.w <= 0 || both.h <= 0, "{:?} and {:?}", placed[0].rect, placed[1].rect);
            assert_eq!(placed[1].rect.x, 3840);
        }
    }

    #[test]
    fn a_monitor_is_cut_from_the_picture_of_the_desktop() {
        // Two plain monitors side by side, the right one white.
        let monitors = wayland::place(&[found("A", (4, 2), IRect::new(0, 0, 4, 2)), found("B", (4, 2), IRect::new(4, 0, 4, 2))]);
        let mut shot = Image::new(8, 2);
        shot.data.chunks_exact_mut(4).for_each(|px| px[3] = 255);
        for y in 0..2 {
            for x in 4..8 {
                shot.data[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let right = wayland::cut(&shot, &monitors, monitors[1].rect);
        assert_eq!((right.w, right.h), (4, 2));
        assert!(right.data.iter().all(|v| *v == 255));
        // A rectangle across both: black on the left, white on the right.
        let across = wayland::cut(&shot, &monitors, IRect::new(3, 0, 2, 1));
        assert_eq!(across.data, [0, 0, 0, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn the_answers_read_back_as_they_were_sent() {
        for answer in [Allowed::NotAsked, Allowed::Yes, Allowed::No, Allowed::Unknown] {
            assert_eq!(Allowed::parse(answer.as_str()), answer);
        }
        assert_eq!(Allowed::parse(""), Allowed::Unknown);
    }

    #[test]
    fn gnome_has_only_answered_for_an_app_it_has_on_record() {
        let record = |of: &[(&str, &str)]| of.iter().map(|(app, answer)| (app.to_string(), vec![answer.to_string()])).collect::<std::collections::HashMap<_, _>>().to_variant();
        assert_eq!(recorded_answer(&record(&[]), "prism"), Allowed::NotAsked);
        assert_eq!(recorded_answer(&record(&[("another", "yes")]), "prism"), Allowed::NotAsked);
        assert_eq!(recorded_answer(&record(&[("prism", "ask")]), "prism"), Allowed::NotAsked);
        assert_eq!(recorded_answer(&record(&[("prism", "yes"), ("another", "no")]), "prism"), Allowed::Yes);
        assert_eq!(recorded_answer(&record(&[("prism", "no")]), "prism"), Allowed::No);
    }

    #[test]
    fn a_picture_drawn_at_another_scale_is_brought_to_the_monitors_own_pixels() {
        // A plain monitor beside one at 200%: the picture is drawn at 200% throughout, so the
        // plain monitor's half of it has four pixels to each of its own.
        let monitors = wayland::place(&[found("A", (2, 2), IRect::new(0, 0, 2, 2)), found("B", (4, 4), IRect::new(2, 0, 2, 2))]);
        let mut shot = Image::new(8, 4);
        shot.data.chunks_exact_mut(4).enumerate().for_each(|(i, px)| px.copy_from_slice(&[(i % 8) as u8 * 10, 0, 0, 255]));
        let plain = wayland::cut(&shot, &monitors, monitors[0].rect);
        assert_eq!((plain.w, plain.h), (2, 2));
        assert_eq!((plain.data[0], plain.data[4]), (10, 30), "one of every two pixels across");
    }

    #[test]
    fn a_png_comes_back_as_it_went_in() {
        let mut img = Image::new(3, 2);
        img.data.chunks_exact_mut(4).enumerate().for_each(|(i, px)| px.copy_from_slice(&[i as u8, 100, 200, 255]));
        let png = prism_core::image::encode_png(&img).unwrap();
        let back = decode_png(&png).unwrap();
        assert_eq!((back.w, back.h, &back.data), (3, 2, &img.data));
        assert!(decode_png(b"not a picture").is_err());
    }
}
