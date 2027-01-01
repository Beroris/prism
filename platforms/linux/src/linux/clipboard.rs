//! The clipboard: a capture as a PNG, or text.
//!
//! On Linux the clipboard holds nothing itself. Whoever copied last is asked for the data when
//! someone pastes, so Prism has to be there to answer for as long as its capture is the thing
//! copied. A thread of the resident process does that, and it has nothing to do with the
//! overlay's window, which is long gone by the time anything is pasted.
//!
//! On an X11 session the answer goes out as an X11 selection. On Wayland an app is only let near
//! the clipboard while it has the keyboard, and Prism has no window to have it with, so there it
//! goes one of two ways:
//! - A compositor's data-control protocol, made for this, if it has one (see `wayland`). Sway,
//!   Hyprland and KDE do.
//! - Otherwise XWayland's clipboard, which GNOME passes on to Wayland apps. It can't be the first
//!   choice: Sway only passes it on while an X11 window has the keyboard, so a capture copied
//!   that way looked copied and couldn't be pasted.

use prism_core::Image;
use std::sync::{Arc, Mutex};
use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, WindowClass};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        MULTIPLE,
        INCR,
        UTF8_STRING,
        TEXT,
        STRING,
        PNG: b"image/png",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
    }
}

/// What's on the clipboard, as Prism put it there.
pub enum Content {
    Png(Vec<u8>),
    Text(String),
}

struct Owner {
    conn: RustConnection,
    window: u32,
    atoms: Atoms,
    content: Mutex<Option<Arc<Content>>>,
}

/// Something too big for one message, being handed over a piece at a time: the requestor
/// deletes the property to ask for the next piece.
struct Transfer {
    requestor: u32,
    property: u32,
    target: u32,
    content: Arc<Content>,
    sent: usize,
}

static OWNER: Mutex<Option<Arc<Owner>>> = Mutex::new(None);

fn bytes(content: &Content) -> &[u8] {
    match content {
        Content::Png(png) => png,
        Content::Text(text) => text.as_bytes(),
    }
}

/// The owner, started if it isn't running or its connection has gone.
fn owner() -> Option<Arc<Owner>> {
    let mut held = OWNER.lock().ok()?;
    if let Some(owner) = held.as_ref()
        && owner.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).is_some()
    {
        return Some(owner.clone());
    }
    *held = start();
    held.clone()
}

fn start() -> Option<Arc<Owner>> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id().ok()?;
    // Never shown: it's only there to own the selection and be written to.
    conn.create_window(0, window, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE)).ok()?;
    let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
    conn.flush().ok()?;
    let owner = Arc::new(Owner { conn, window, atoms, content: Mutex::new(None) });
    let serving = owner.clone();
    std::thread::Builder::new()
        .name("prism-clipboard".into())
        .spawn(move || {
            let _ = crate::linux::crash::guard(|| serve(&serving));
        })
        .ok()?;
    Some(owner)
}

/// Make `content` the thing copied. Returns whether the clipboard is now Prism's.
fn offer(content: Content) -> bool {
    use crate::linux::session;
    let content = Arc::new(content);
    if session::display() == session::Display::Wayland && wayland::offer(content.clone()) {
        return true;
    }
    if !session::has_x11() {
        return false;
    }
    let Some(owner) = owner() else { return false };
    if let Ok(mut held) = owner.content.lock() {
        *held = Some(content);
    }
    let taken = (|| {
        owner.conn.set_selection_owner(owner.window, owner.atoms.CLIPBOARD, x11rb::CURRENT_TIME).ok()?;
        let now = owner.conn.get_selection_owner(owner.atoms.CLIPBOARD).ok()?.reply().ok()?;
        Some(now.owner == owner.window)
    })();
    taken.unwrap_or(false)
}

/// Put a capture on the clipboard, as a PNG. `png` is the picture already encoded, if it is.
pub fn set_image(img: &Image, png: Option<&[u8]>) -> bool {
    let png = match png {
        Some(png) => png.to_vec(),
        None => match prism_core::image::encode_png(img) {
            Ok(png) => png,
            Err(_) => return false,
        },
    };
    offer(Content::Png(png))
}

pub fn set_text(text: &str) -> bool {
    offer(Content::Text(text.to_string()))
}

/// The targets a piece of content can be asked for as.
fn targets(atoms: &Atoms, content: &Content) -> Vec<u32> {
    match content {
        Content::Png(_) => vec![atoms.TARGETS, atoms.PNG],
        Content::Text(_) => vec![atoms.TARGETS, atoms.UTF8_STRING, atoms.TEXT_PLAIN_UTF8, atoms.TEXT_PLAIN, atoms.STRING, atoms.TEXT],
    }
}

/// Answer whoever asks for the clipboard, until the connection closes. Asleep in between.
fn serve(owner: &Owner) {
    let conn = &owner.conn;
    let atoms = &owner.atoms;
    // The most that fits in one request, with room for the request itself.
    let most = conn.maximum_request_bytes().saturating_sub(256).max(4096);
    let mut transfers: Vec<Transfer> = Vec::new();
    while let Ok(event) = conn.wait_for_event() {
        match event {
            Event::SelectionRequest(request) => {
                let content = owner.content.lock().ok().and_then(|held| held.clone());
                let given = content.and_then(|content| answer(conn, atoms, &request, content, most, &mut transfers));
                let reply = SelectionNotifyEvent {
                    response_type: xproto::SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    // No property means "can't give you that".
                    property: given.unwrap_or(x11rb::NONE),
                };
                let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, reply);
                let _ = conn.flush();
            }
            Event::SelectionClear(clear) if clear.selection == atoms.CLIPBOARD => {
                // Something else was copied. Prism's capture is no longer wanted: let it go.
                if let Ok(mut held) = owner.content.lock() {
                    *held = None;
                }
            }
            Event::PropertyNotify(note) if note.state == Property::DELETE => {
                let Some(at) = transfers.iter().position(|t| t.requestor == note.window && t.property == note.atom) else { continue };
                let transfer = &mut transfers[at];
                let all = bytes(&transfer.content);
                let piece = &all[transfer.sent.min(all.len())..(transfer.sent + most).min(all.len())];
                let _ = conn.change_property8(PropMode::REPLACE, transfer.requestor, transfer.property, transfer.target, piece);
                transfer.sent += piece.len();
                if piece.is_empty() {
                    // An empty piece says that was all of it.
                    let _ = conn.change_window_attributes(transfer.requestor, &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT));
                    transfers.remove(at);
                }
                let _ = conn.flush();
            }
            _ => {}
        }
    }
}

/// Write what `request` asks for onto the requestor's window. Returns the property it was
/// written to, or `None` if it can't be given.
fn answer(conn: &RustConnection, atoms: &Atoms, request: &SelectionRequestEvent, content: Arc<Content>, most: usize, transfers: &mut Vec<Transfer>) -> Option<u32> {
    if request.selection != atoms.CLIPBOARD {
        return None;
    }
    // Old clients leave the property out and mean the target's own name.
    let property = if request.property == x11rb::NONE { request.target } else { request.property };
    let offered = targets(atoms, &content);
    if request.target == atoms.TARGETS {
        conn.change_property32(PropMode::REPLACE, request.requestor, property, AtomEnum::ATOM, &offered).ok()?;
        return Some(property);
    }
    if !offered.contains(&request.target) {
        return None;
    }
    let data = bytes(&content);
    if data.len() <= most {
        conn.change_property8(PropMode::REPLACE, request.requestor, property, request.target, data).ok()?;
        return Some(property);
    }
    // Too big for one go: say how much is coming, and hand it over as it's asked for.
    conn.change_window_attributes(request.requestor, &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE)).ok()?;
    conn.change_property32(PropMode::REPLACE, request.requestor, property, atoms.INCR, &[data.len() as u32]).ok()?;
    transfers.retain(|t| !(t.requestor == request.requestor && t.property == property));
    transfers.push(Transfer { requestor: request.requestor, property, target: request.target, content, sent: 0 });
    Some(property)
}

/// Read the clipboard back as `target` ("image/png", "UTF8_STRING"), through a connection of
/// this call's own: for checking that what was copied can be pasted.
pub fn read_back(target: &str) -> Option<Vec<u8>> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id().ok()?;
    conn.create_window(0, window, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE)).ok()?;
    let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
    let target = conn.intern_atom(false, target.as_bytes()).ok()?.reply().ok()?.atom;
    let property = conn.intern_atom(false, b"PRISM_READ_BACK").ok()?.reply().ok()?.atom;
    conn.convert_selection(window, atoms.CLIPBOARD, target, property, x11rb::CURRENT_TIME).ok()?;
    conn.flush().ok()?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut data = Vec::new();
    let mut in_pieces = false;
    let read = |data: &mut Vec<u8>| -> Option<(u32, usize)> {
        let reply = conn.get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX / 4).ok()?.reply().ok()?;
        data.extend_from_slice(&reply.value);
        Some((reply.type_, reply.value.len()))
    };
    while std::time::Instant::now() < until {
        let Some(event) = conn.poll_for_event().ok()? else {
            std::thread::sleep(std::time::Duration::from_millis(5));
            continue;
        };
        match event {
            Event::SelectionNotify(note) if note.property == x11rb::NONE => return None,
            Event::SelectionNotify(_) => {
                let mut first = Vec::new();
                let (kind, _) = read(&mut first)?;
                if kind != atoms.INCR {
                    return Some(first);
                }
                in_pieces = true;
                conn.flush().ok()?;
            }
            Event::PropertyNotify(note) if in_pieces && note.atom == property && note.state == Property::NEW_VALUE => {
                let (_, len) = read(&mut data)?;
                conn.flush().ok()?;
                if len == 0 {
                    return Some(data);
                }
            }
            _ => {}
        }
    }
    None
}

/// A compositor's data-control protocol, which lets an app with no window set the clipboard.
/// wlroots compositors and KDE have it; GNOME doesn't.
mod wayland {
    use super::Content;
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::sync::{Arc, Mutex, mpsc};
    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols_wlr::data_control::v1::client::{zwlr_data_control_device_v1 as device, zwlr_data_control_manager_v1 as manager, zwlr_data_control_source_v1 as source};

    struct State {
        seat: Option<wl_seat::WlSeat>,
        manager: Option<manager::ZwlrDataControlManagerV1>,
        content: Option<Arc<Content>>,
        /// Someone else copied something: Prism's turn is over.
        replaced: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(state: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_registry::Event::Global { name, interface, version } = event {
                match interface.as_str() {
                    "wl_seat" if state.seat.is_none() => state.seat = Some(registry.bind(name, version.min(2), qh, ())),
                    "zwlr_data_control_manager_v1" => state.manager = Some(registry.bind(name, version.min(2), qh, ())),
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for State {
        fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<manager::ZwlrDataControlManagerV1, ()> for State {
        fn event(_: &mut Self, _: &manager::ZwlrDataControlManagerV1, _: manager::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<device::ZwlrDataControlDeviceV1, ()> for State {
        fn event(_: &mut Self, _: &device::ZwlrDataControlDeviceV1, _: device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}

        wayland_client::event_created_child!(State, device::ZwlrDataControlDeviceV1, [
            device::EVT_DATA_OFFER_OPCODE => (wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, ()),
        ]);
    }

    impl Dispatch<wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, ()> for State {
        fn event(
            _: &mut Self,
            _: &wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
            _: wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<source::ZwlrDataControlSourceV1, ()> for State {
        fn event(state: &mut Self, _: &source::ZwlrDataControlSourceV1, event: source::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match event {
                source::Event::Send { fd, .. } => {
                    if let Some(content) = state.content.clone() {
                        send(fd, content);
                    }
                }
                source::Event::Cancelled => state.replaced = true,
                _ => {}
            }
        }
    }

    /// Write the content down the pipe the pasting app reads from, on a thread of its own: a
    /// reader that's slow, or never reads, mustn't hold up the next paste.
    fn send(fd: OwnedFd, content: Arc<Content>) {
        let _ = std::thread::Builder::new().name("prism-paste".into()).spawn(move || {
            let mut pipe = std::fs::File::from(fd);
            let _ = pipe.write_all(super::bytes(&content));
        });
    }

    /// Held for the thread that's answering for the clipboard now: dropping it tells it to stop.
    static SERVING: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);

    /// Whether the compositor took it. It can't if it has no data-control.
    pub fn offer(content: Arc<Content>) -> bool {
        let Ok(mut serving) = SERVING.lock() else { return false };
        // One thread serves one copy, and ends when something else is copied. A new copy
        // starts a new one; the old one is told to stop by its channel closing.
        let (give, taken) = mpsc::channel::<bool>();
        let (next, stop) = mpsc::channel::<()>();
        *serving = Some(next);
        let started = std::thread::Builder::new().name("prism-clipboard".into()).spawn(move || {
            let _ = crate::linux::crash::guard(|| serve(content, give, stop));
        });
        started.is_ok() && taken.recv_timeout(std::time::Duration::from_secs(3)).unwrap_or(false)
    }

    fn serve(content: Arc<Content>, taken: mpsc::Sender<bool>, stop: mpsc::Receiver<()>) {
        let outcome = (|| {
            let connection = Connection::connect_to_env().ok()?;
            let mut queue = connection.new_event_queue::<State>();
            let qh = queue.handle();
            let _registry = connection.display().get_registry(&qh, ());
            let mut state = State { seat: None, manager: None, content: None, replaced: false };
            queue.roundtrip(&mut state).ok()?;
            let (seat, manager) = (state.seat.clone()?, state.manager.clone()?);
            let device = manager.get_data_device(&seat, &qh, ());
            let source = manager.create_data_source(&qh, ());
            let kinds: &[&str] = match &*content {
                Content::Png(_) => &["image/png"],
                Content::Text(_) => &["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"],
            };
            for kind in kinds {
                source.offer(kind.to_string());
            }
            state.content = Some(content);
            device.set_selection(Some(&source));
            queue.roundtrip(&mut state).ok()?;
            Some((queue, state))
        })();
        let Some((mut queue, mut state)) = outcome else {
            let _ = taken.send(false);
            return;
        };
        let _ = taken.send(true);
        // Asleep until someone pastes, or something else is copied.
        while !state.replaced && queue.blocking_dispatch(&mut state).is_ok() {
            if matches!(stop.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                break;
            }
        }
    }
}
