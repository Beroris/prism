//! Global shortcuts: "Ctrl+Alt+S" as text, and getting the session to tell Prism when it's
//! pressed.
//!
//! - On X11 the keys are grabbed on the root window, as any X11 app may.
//! - On Wayland no app may listen for keys it isn't given. Where the desktop has the
//!   GlobalShortcuts portal, Prism asks it for its shortcuts: the desktop shows them to the
//!   user once to confirm, and from then on it owns which keys they are.
//! - Where there's neither, there are no shortcuts from Prism. Settings says so, and shows
//!   the commands (`prism --region` and so on) to bind in the desktop's own keyboard settings.

use super::portal;
use super::session::{self, Display};
use super::util::APP_ID;
use gio::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CTRL: u8 = 1;
pub const ALT: u8 = 2;
pub const SHIFT: u8 = 4;
pub const SUPER: u8 = 8;

/// The shortcuts Prism has, in the order Settings lists them.
pub const SLOTS: usize = 5;
/// What each is called to the portal, which is also its command: `prism --region`.
pub const IDS: [&str; SLOTS] = ["region", "screen", "text", "last", "last-markup"];
/// What each does, as the desktop shows it when it asks the user to confirm them.
pub const DESCRIPTIONS: [&str; SLOTS] = ["Capture a region", "Capture the screen", "Copy text from the screen", "Capture the last region again", "Open the last region to mark up"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: u8,
    /// The key's name as the settings file writes it: "S", "F12", "PrintScreen".
    pub key: String,
}

/// The keys a shortcut can end in, beside letters, digits and F1 to F24: the name in the
/// settings file, other ways of writing it, its X11 keysym, and its name to xkb.
const NAMED: [(&str, &[&str], u32, &str); 11] = [
    ("PrintScreen", &["PRTSC", "PRTSCN", "PRINT", "SNAPSHOT"], 0xFF61, "Print"),
    ("Space", &[], 0x20, "space"),
    ("Insert", &["INS"], 0xFF63, "Insert"),
    ("Delete", &["DEL"], 0xFFFF, "Delete"),
    ("Home", &[], 0xFF50, "Home"),
    ("End", &[], 0xFF57, "End"),
    ("PageUp", &["PGUP"], 0xFF55, "Prior"),
    ("PageDown", &["PGDN"], 0xFF56, "Next"),
    ("Pause", &[], 0xFF13, "Pause"),
    ("ScrollLock", &[], 0xFF14, "Scroll_Lock"),
    ("Tab", &[], 0xFF09, "Tab"),
];

/// A key's name as the settings file writes it, from however it was typed.
fn key_name(text: &str) -> Option<String> {
    let upper = text.trim().to_ascii_uppercase();
    if let Some((name, ..)) = NAMED.iter().find(|(name, other, ..)| name.to_ascii_uppercase() == upper || other.contains(&upper.as_str())) {
        return Some(name.to_string());
    }
    if let Some(n) = upper.strip_prefix('F').and_then(|d| d.parse::<u32>().ok())
        && (1..=24).contains(&n)
    {
        return Some(format!("F{n}"));
    }
    let mut chars = upper.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_string()),
        _ => None,
    }
}

/// Parse "Ctrl+Shift+S". Empty text means "no shortcut" and returns `Ok(None)`.
pub fn parse(text: &str) -> Result<Option<Chord>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let (key, modifiers) = parts.split_last().ok_or("empty shortcut")?;
    let mut mods = 0;
    for m in modifiers {
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => CTRL,
            "shift" => SHIFT,
            "alt" => ALT,
            "super" | "win" | "meta" => SUPER,
            other => return Err(format!("unknown modifier \"{other}\" in \"{text}\"")),
        };
    }
    let key = key_name(key).ok_or_else(|| format!("unknown key \"{key}\" in \"{text}\""))?;
    Ok(Some(Chord { mods, key }))
}

impl Chord {
    /// The key as X11 knows it. Letters are their small form, which is the key itself.
    pub fn keysym(&self) -> u32 {
        if let Some((_, _, sym, _)) = NAMED.iter().find(|(name, ..)| *name == self.key) {
            return *sym;
        }
        if let Some(n) = self.key.strip_prefix('F').and_then(|d| d.parse::<u32>().ok()) {
            return 0xFFBE + n - 1;
        }
        self.key.chars().next().map(|c| c.to_ascii_lowercase() as u32).unwrap_or(0)
    }

    /// The shortcut as the portal is told it: "CTRL+ALT+s", in the words of the XDG
    /// shortcuts specification.
    pub fn trigger(&self) -> String {
        let mut parts: Vec<String> = [(CTRL, "CTRL"), (ALT, "ALT"), (SHIFT, "SHIFT"), (SUPER, "LOGO")].into_iter().filter(|(bit, _)| self.mods & bit != 0).map(|(_, name)| name.to_string()).collect();
        parts.push(match NAMED.iter().find(|(name, ..)| *name == self.key) {
            Some((_, _, _, xkb)) => xkb.to_string(),
            None if self.key.len() == 1 => self.key.to_ascii_lowercase(),
            None => self.key.clone(),
        });
        parts.join("+")
    }
}

/// The settings file's name for the key with this keysym, for the keys `parse` understands.
/// Keysyms are what both X11 and GTK call keys by.
pub fn name_from_keysym(sym: u32) -> Option<String> {
    if let Some((name, ..)) = NAMED.iter().find(|(_, _, s, _)| *s == sym) {
        return Some(name.to_string());
    }
    match sym {
        0xFFBE..=0xFFD5 => Some(format!("F{}", sym - 0xFFBE + 1)),
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(sym).map(String::from),
        0x61..=0x7A => char::from_u32(sym - 0x20).map(String::from),
        // Print Screen with Alt held is "SysRq" on most keyboards.
        0xFF15 => Some("PrintScreen".to_string()),
        _ => None,
    }
}

/// Modifier keys held with a recorded key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

/// Keys that can be a shortcut on their own, or with only Shift: none of them types anything.
fn stands_alone(key: &str) -> bool {
    matches!(key, "PrintScreen" | "Pause" | "ScrollLock") || key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| (13..=24).contains(&n))
}

/// The settings text for keys pressed in the shortcut recorder, as "Ctrl+Alt+Shift+Super+Key",
/// or why they can't be a shortcut.
pub fn recorded(held: Held, keysym: u32) -> Result<String, String> {
    let key = name_from_keysym(keysym).ok_or("That key can't be a shortcut. Try a letter, a number or Print Screen.")?;
    if !(held.ctrl || held.alt || held.logo || stands_alone(&key)) {
        return Err("Add Ctrl, Alt or Super, so that typing still works.".to_string());
    }
    let mut parts = Vec::new();
    for (on, name) in [(held.ctrl, "Ctrl"), (held.alt, "Alt"), (held.shift, "Shift"), (held.logo, "Super")] {
        if on {
            parts.push(name);
        }
    }
    parts.push(&key);
    Ok(parts.join("+"))
}

/// A key's name as its key cap shows it.
pub fn cap_label(part: &str) -> &str {
    match part {
        "PrintScreen" => "PrtSc",
        "ScrollLock" => "ScrLk",
        "PageUp" => "PgUp",
        "PageDown" => "PgDn",
        "Win" | "Meta" => "Super",
        other => other,
    }
}

/// How this session lets Prism have shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Grabbed on the X11 root window. Prism decides the keys.
    X11,
    /// Through the GlobalShortcuts portal. The desktop decides the keys, starting from the
    /// ones Prism suggests.
    Portal,
    /// Not at all: bind the commands in the desktop's keyboard settings.
    Unavailable,
}

impl How {
    pub fn as_str(self) -> &'static str {
        match self {
            How::X11 => "x11",
            How::Portal => "portal",
            How::Unavailable => "none",
        }
    }
}

/// What Settings shows about the shortcuts.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// "x11", "portal" or "none".
    pub how: String,
    /// On the portal: the keys the desktop has for each shortcut, in its own words. Empty for
    /// one it hasn't bound.
    pub bound: Vec<String>,
    /// Why there are no shortcuts, or what's still waiting on the user.
    pub note: String,
}

type Press = Arc<dyn Fn(usize) + Send + Sync>;

/// Prism's shortcuts, however this session does them. Lives on the main thread.
pub struct Shortcuts {
    how: How,
    press: Press,
    x11: RefCell<Option<Arc<x11::Grabs>>>,
    portal: Rc<RefCell<Portal>>,
}

#[derive(Default)]
struct Portal {
    session: Option<String>,
    /// Kept for as long as the shortcuts are wanted: dropping them stops the listening.
    listening: Vec<gio::SignalSubscription>,
    asking: Option<portal::Pending>,
    bound: Vec<String>,
    note: String,
    /// The desktop won't take shortcuts from this copy of Prism at all, so the commands are
    /// what there is to offer.
    refused: bool,
    /// Called when `bound` or `note` has changed, so whatever shows them can catch up.
    changed: Option<Rc<dyn Fn()>>,
}

/// Whether the session has the GlobalShortcuts portal.
fn portal_offered() -> bool {
    super::dbus::session().is_some_and(|bus| portal::version(&bus, "org.freedesktop.portal.GlobalShortcuts").is_some())
}

impl Shortcuts {
    /// `press` is called with a shortcut's place in [`IDS`] when it's pressed, on whichever
    /// thread hears of it.
    /// `changed` is called on the main thread when what [`Shortcuts::status`] says has changed.
    pub fn new(press: impl Fn(usize) + Send + Sync + 'static, changed: impl Fn() + 'static) -> Shortcuts {
        let how = match std::env::var("PRISM_SHORTCUTS").as_deref() {
            // For trying Prism out without it asking the desktop for anything.
            Ok("off") => How::Unavailable,
            _ => match session::display() {
                Display::X11 => How::X11,
                Display::Wayland if portal_offered() => How::Portal,
                _ => How::Unavailable,
            },
        };
        let note = match how {
            How::Unavailable if session::display() == Display::Wayland => format!("{} doesn't let apps set global shortcuts.", session::desktop_name()),
            How::Unavailable => "There's no display to take shortcuts from.".to_string(),
            _ => String::new(),
        };
        Shortcuts { how, press: Arc::new(press), x11: RefCell::new(None), portal: Rc::new(RefCell::new(Portal { note, changed: Some(Rc::new(changed)), ..Portal::default() })) }
    }

    pub fn how(&self) -> How {
        self.how
    }

    pub fn status(&self) -> Status {
        let portal = self.portal.borrow();
        let how = if portal.refused { How::Unavailable } else { self.how };
        Status { how: how.as_str().to_string(), bound: portal.bound.clone(), note: portal.note.clone() }
    }

    /// Take these shortcuts, one for each of [`IDS`]; empty text is none. Returns the ones
    /// that couldn't be taken, with why. On the portal nothing is known yet when this returns:
    /// see [`Shortcuts::status`] later.
    pub fn set(&self, keys: &[String; SLOTS]) -> Vec<(usize, String)> {
        match self.how {
            How::X11 => {
                let mut held = self.x11.borrow_mut();
                if held.is_none() {
                    *held = x11::Grabs::start(self.press.clone());
                }
                match held.as_ref() {
                    Some(grabs) => grabs.set(keys),
                    None => keys.iter().enumerate().filter(|(_, k)| !k.trim().is_empty()).map(|(i, k)| (i, format!("{k} couldn't be registered: the X server didn't answer"))).collect(),
                }
            }
            How::Portal => {
                self.bind(keys);
                Vec::new()
            }
            How::Unavailable => Vec::new(),
        }
    }

    /// Let go of every shortcut: while Settings records a new one, and on the way out.
    pub fn release(&self) {
        if let Some(grabs) = self.x11.borrow().as_ref() {
            grabs.set(&Default::default());
        }
    }

    /// Open the desktop's own settings for Prism's shortcuts, where it has such a thing.
    pub fn configure(&self) -> bool {
        let Some(bus) = super::dbus::session() else { return false };
        let Some(session) = self.portal.borrow().session.clone() else { return false };
        let Ok(path) = glib::variant::ObjectPath::try_from(session) else { return false };
        let args = glib::Variant::tuple_from_iter([path.to_variant(), "".to_variant(), super::dbus::dict(&[])]);
        super::dbus::call(&bus, portal::DESKTOP, portal::OBJECT, "org.freedesktop.portal.GlobalShortcuts", "ConfigureShortcuts", Some(&args), 3000).is_ok()
    }

    /// Ask the portal for the shortcuts, once: after that the desktop has them, and which keys
    /// they are is changed there.
    fn bind(&self, keys: &[String; SLOTS]) {
        let Some(bus) = super::dbus::session() else { return };
        if self.portal.borrow().session.is_some() || self.portal.borrow().asking.is_some() {
            return;
        }
        let wanted: Vec<(usize, Chord)> = keys.iter().enumerate().filter_map(|(i, k)| parse(k).ok().flatten().map(|chord| (i, chord))).collect();
        if wanted.is_empty() {
            return;
        }
        let state = self.portal.clone();
        let press = self.press.clone();
        let create = |token: &str| glib::Variant::tuple_from_iter([super::dbus::dict(&[("handle_token", token.to_variant()), ("session_handle_token", portal::token().to_variant())])]);
        let bus_then = bus.clone();
        let asking = portal::request(&bus, "org.freedesktop.portal.GlobalShortcuts", "CreateSession", create, move |answer| {
            let session = match answer.map(|results| results.lookup::<String>("session_handle").ok().flatten()) {
                Ok(Some(session)) => session,
                Ok(None) => return state.borrow_mut().failed("the desktop gave no session".into()),
                Err(why) => return state.borrow_mut().failed(why.to_string()),
            };
            let Ok(path) = glib::variant::ObjectPath::try_from(session.clone()) else { return state.borrow_mut().failed("the desktop gave no session".into()) };
            // Listening before binding, so nothing pressed in between is missed.
            let pressed = {
                let (session, press) = (session.clone(), press.clone());
                bus_then.subscribe_to_signal(Some(portal::DESKTOP), Some("org.freedesktop.portal.GlobalShortcuts"), Some("Activated"), Some(portal::OBJECT), None, gio::DBusSignalFlags::NONE, move |signal| {
                    let of = signal.parameters.child_value(0).str().map(str::to_string);
                    let id = signal.parameters.child_value(1).str().map(str::to_string);
                    if of.as_deref() == Some(session.as_str())
                        && let Some(slot) = id.and_then(|id| IDS.iter().position(|known| *known == id))
                    {
                        let token = glib::VariantDict::new(Some(&signal.parameters.child_value(3))).lookup::<String>("activation_token").ok().flatten();
                        if let Ok(mut held) = TOKEN.lock() {
                            *held = token;
                        }
                        press(slot);
                    }
                })
            };
            let changed = {
                let (session, state) = (session.clone(), state.clone());
                bus_then.subscribe_to_signal(Some(portal::DESKTOP), Some("org.freedesktop.portal.GlobalShortcuts"), Some("ShortcutsChanged"), Some(portal::OBJECT), None, gio::DBusSignalFlags::NONE, move |signal| {
                    if signal.parameters.child_value(0).str() == Some(session.as_str()) {
                        state.borrow_mut().bound = bound(&signal.parameters.child_value(1));
                        Portal::tell(&state);
                    }
                })
            };
            {
                let mut held = state.borrow_mut();
                held.session = Some(session);
                held.listening = vec![pressed, changed];
                held.note = format!("Waiting for you to confirm the shortcuts in {}'s dialog.", session::desktop_name());
            }
            let shortcuts: Vec<glib::Variant> = wanted
                .iter()
                .map(|(slot, chord)| glib::Variant::tuple_from_iter([IDS[*slot].to_variant(), super::dbus::dict(&[("description", DESCRIPTIONS[*slot].to_variant()), ("preferred_trigger", chord.trigger().to_variant())])]))
                .collect();
            let list = glib::Variant::array_from_iter_with_type(glib::VariantTy::new("(sa{sv})").expect("a valid type"), shortcuts);
            let bind = move |token: &str| glib::Variant::tuple_from_iter([path.to_variant(), list, "".to_variant(), super::dbus::dict(&[("handle_token", token.to_variant())])]);
            let state_then = state.clone();
            let asking = portal::request(&bus_then, "org.freedesktop.portal.GlobalShortcuts", "BindShortcuts", bind, move |answer| {
                let mut held = state_then.borrow_mut();
                held.asking = None;
                match answer {
                    Ok(results) => {
                        held.bound = results.lookup_value("shortcuts", None).map(|list| bound(&list)).unwrap_or_default();
                        held.note = String::new();
                    }
                    Err(portal::Failure::Declined) => held.note = format!("The shortcuts weren't confirmed. Start Prism again to be asked, or add them in {}'s keyboard settings.", session::desktop_name()),
                    Err(why) => held.note = format!("The desktop couldn't set the shortcuts: {why}."),
                }
                drop(held);
                Portal::tell(&state_then);
            });
            state.borrow_mut().asking = Some(asking);
            Portal::tell(&state);
        });
        // The answer may have come already, and put the next ask in this one's place.
        let mut held = self.portal.borrow_mut();
        if held.session.is_none() && held.asking.is_none() {
            held.asking = Some(asking);
        }
    }
}

impl Portal {
    fn failed(&mut self, why: String) {
        self.asking = None;
        // The portal knows an app by its desktop entry, and gives shortcuts to nothing else.
        // A copy run from a folder has none.
        if why.contains("app id is required") {
            self.refused = true;
            self.note = format!("{} gives shortcuts only to installed apps, and this copy of Prism isn't installed.", session::desktop_name());
        } else {
            self.note = format!("The desktop couldn't set the shortcuts: {why}.");
        }
    }

    /// Say that the keys or the note changed. Nothing of the state is held while it's said.
    fn tell(state: &Rc<RefCell<Portal>>) {
        let changed = state.borrow().changed.clone();
        if let Some(changed) = changed {
            changed();
        }
    }
}

/// Leave to bring a window to the front, which the desktop gave with the last shortcut pressed.
static TOKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// That leave, to be used once.
pub fn take_token() -> Option<String> {
    TOKEN.lock().ok()?.take()
}

/// A shortcut as the desktop describes it, in the words Prism uses. GNOME's description is
/// "Press <Control><Alt>s", with the first word in the user's language. One that isn't in that
/// form is shown as it came.
fn readable(description: &str) -> String {
    let as_given = || description.to_string();
    let Some(start) = description.find('<') else { return as_given() };
    let mut rest = &description[start..];
    let mut held = [false; 4];
    while let Some((name, after)) = rest.strip_prefix('<').and_then(|rest| rest.split_once('>')) {
        let place = match name {
            "Control" | "Ctrl" | "Primary" => 0,
            "Alt" => 1,
            "Shift" => 2,
            "Super" | "Meta" => 3,
            _ => return as_given(),
        };
        held[place] = true;
        rest = after;
    }
    if rest.is_empty() || rest.contains(|c: char| c.is_whitespace() || c == '<') {
        return as_given();
    }
    let key = match rest {
        "Print" => "PrtSc".to_string(),
        _ if rest.chars().count() == 1 => rest.to_uppercase(),
        _ => rest.to_string(),
    };
    let held = ["Ctrl", "Alt", "Shift", "Super"].into_iter().zip(held).filter(|(_, held)| *held).map(|(name, _)| name);
    held.chain([key.as_str()]).collect::<Vec<_>>().join("+")
}

/// From the portal's list of shortcuts: the keys the desktop has for each of [`IDS`].
fn bound(list: &glib::Variant) -> Vec<String> {
    let mut keys = vec![String::new(); SLOTS];
    for entry in list.iter() {
        let id = entry.child_value(0).str().map(str::to_string).unwrap_or_default();
        let facts = glib::VariantDict::new(Some(&entry.child_value(1)));
        if let Some(slot) = IDS.iter().position(|known| *known == id) {
            keys[slot] = facts.lookup::<String>("trigger_description").ok().flatten().map(|keys| readable(&keys)).unwrap_or_default();
        }
    }
    keys
}

/// Whether the portals took Prism's name when it started.
static REGISTERED: AtomicBool = AtomicBool::new(false);

/// Whether the portals know this process as Prism, and so keep what the user allows under its
/// name. Either they were told, or they're older than that (Ubuntu 24.04's are) and go by the
/// systemd unit it was started in: the app launcher names that after the app, a terminal after
/// itself.
pub fn known_to_portals() -> bool {
    REGISTERED.load(Ordering::Relaxed) || std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|groups| unit_is_prisms(&groups))
}

fn unit_is_prisms(groups: &str) -> bool {
    let unit = groups.trim_end().rsplit('/').next().unwrap_or_default();
    // "app-gnome-io.github.beroris.Prism-1234.scope", or "app-io.github.beroris.Prism@autostart.service".
    unit.strip_prefix("app-").is_some_and(|rest| rest.split(['-', '@']).any(|part| part == APP_ID))
}

/// Tell the portals who this is, so the desktop's dialogs and settings say "Prism". It can
/// only be done for an app the desktop knows by a desktop entry, so it's skipped for a copy
/// that isn't installed. It has to come before anything else is asked of a portal.
pub fn register_with_portals() -> bool {
    let Some(bus) = super::dbus::session() else { return false };
    if gio::DesktopAppInfo::new(&format!("{APP_ID}.desktop")).is_none() {
        return false;
    }
    let args = glib::Variant::tuple_from_iter([APP_ID.to_variant(), super::dbus::dict(&[])]);
    super::dbus::call(&bus, portal::DESKTOP, portal::OBJECT, "org.freedesktop.host.portal.Registry", "Register", Some(&args), 3000).map_err(|e| super::util::log(&format!("the portals didn't take Prism's name: {e}"))).is_ok_and(|_| {
        REGISTERED.store(true, Ordering::Relaxed);
        true
    })
}

mod x11 {
    use super::{ALT, CTRL, Press, SHIFT, SLOTS, SUPER, parse};
    use std::sync::{Arc, Mutex};
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, ModMask};
    use x11rb::rust_connection::RustConnection;

    const NUM_LOCK: u32 = 0xFF7F;

    pub struct Grabs {
        conn: RustConnection,
        root: u32,
        /// What's grabbed now: the key, the modifiers held with it, and whose shortcut it is.
        held: Mutex<Vec<(u8, u16, usize)>>,
    }

    impl Grabs {
        /// Connect, and start the thread that hears the keys. It sleeps until one is pressed.
        pub fn start(press: Press) -> Option<Arc<Grabs>> {
            let (conn, screen) = x11rb::connect(None).ok()?;
            let root = conn.setup().roots[screen].root;
            let grabs = Arc::new(Grabs { conn, root, held: Mutex::new(Vec::new()) });
            let hearing = grabs.clone();
            std::thread::Builder::new()
                .name("prism-shortcuts".into())
                .spawn(move || {
                    let ignored = hearing.locks();
                    while let Ok(event) = hearing.conn.wait_for_event() {
                        let Event::KeyPress(key) = event else { continue };
                        // The grab holds the whole keyboard until the key is let go. Give it
                        // back now, so the overlay that's about to open can have it.
                        let _ = hearing.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
                        let _ = hearing.conn.flush();
                        let state = u16::from(key.state) & !ignored & 0xFF;
                        let slot = hearing.held.lock().ok().and_then(|held| held.iter().find(|(code, mods, _)| *code == key.detail && *mods == state).map(|(_, _, slot)| *slot));
                        if let Some(slot) = slot {
                            press(slot);
                        }
                    }
                })
                .ok()?;
            Some(grabs)
        }

        /// The modifier bits that Caps Lock and Num Lock set, which mustn't stop a shortcut.
        fn locks(&self) -> u16 {
            u16::from(ModMask::LOCK) | self.num_lock()
        }

        fn num_lock(&self) -> u16 {
            let found = (|| {
                let codes = self.keycodes(NUM_LOCK);
                let map = self.conn.get_modifier_mapping().ok()?.reply().ok()?;
                let per = map.keycodes_per_modifier() as usize;
                (0..8).find(|row| map.keycodes[row * per..(row + 1) * per].iter().any(|code| *code != 0 && codes.contains(code))).map(|row| 1u16 << row)
            })();
            found.unwrap_or(u16::from(ModMask::M2))
        }

        /// The keys that give `keysym` unshifted or shifted, on the keyboard as it's laid out.
        fn keycodes(&self, keysym: u32) -> Vec<u8> {
            let setup = self.conn.setup();
            let (first, last) = (setup.min_keycode, setup.max_keycode);
            let Some(map) = self.conn.get_keyboard_mapping(first, last - first + 1).ok().and_then(|c| c.reply().ok()) else { return Vec::new() };
            let per = map.keysyms_per_keycode as usize;
            map.keysyms.chunks(per.max(1)).enumerate().filter(|(_, syms)| syms.iter().take(2).any(|s| *s == keysym)).map(|(i, _)| first + i as u8).collect()
        }

        /// Grab these shortcuts in place of the ones held. Returns the ones that couldn't be.
        pub fn set(&self, keys: &[String; SLOTS]) -> Vec<(usize, String)> {
            let Ok(mut held) = self.held.lock() else { return Vec::new() };
            let (num, caps) = (self.num_lock(), u16::from(ModMask::LOCK));
            let with_locks = [0, num, caps, num | caps];
            for (code, mods, _) in held.drain(..) {
                for lock in with_locks {
                    let _ = self.conn.ungrab_key(code, self.root, ModMask::from(mods | lock));
                }
            }
            let mut failed = Vec::new();
            for (slot, text) in keys.iter().enumerate() {
                let chord = match parse(text) {
                    Ok(Some(chord)) => chord,
                    Ok(None) => continue,
                    Err(why) => {
                        failed.push((slot, why));
                        continue;
                    }
                };
                let mut mods = 0u16;
                for (bit, mask) in [(SHIFT, ModMask::SHIFT), (CTRL, ModMask::CONTROL), (ALT, ModMask::M1), (SUPER, ModMask::M4)] {
                    if chord.mods & bit != 0 {
                        mods |= u16::from(mask);
                    }
                }
                let Some(code) = self.keycodes(chord.keysym()).into_iter().next() else {
                    failed.push((slot, format!("{text} isn't a key on this keyboard")));
                    continue;
                };
                if held.iter().any(|(c, m, _)| *c == code && *m == mods) {
                    failed.push((slot, format!("{text} is used twice")));
                    continue;
                }
                // With and without Caps Lock and Num Lock, which are modifiers to X11.
                let taken = with_locks.iter().all(|lock| {
                    self.conn.grab_key(true, self.root, ModMask::from(mods | lock), code, GrabMode::ASYNC, GrabMode::ASYNC).ok().is_some_and(|cookie| cookie.check().is_ok())
                });
                if taken {
                    held.push((code, mods, slot));
                } else {
                    for lock in with_locks {
                        let _ = self.conn.ungrab_key(code, self.root, ModMask::from(mods | lock));
                    }
                    failed.push((slot, format!("{text} is already used by another app")));
                }
            }
            let _ = self.conn.flush();
            failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_shortcuts() {
        assert_eq!(parse("PrintScreen").unwrap(), Some(Chord { mods: 0, key: "PrintScreen".into() }));
        assert_eq!(parse("ctrl + shift + s").unwrap(), Some(Chord { mods: CTRL | SHIFT, key: "S".into() }));
        assert_eq!(parse("Win+F12").unwrap(), Some(Chord { mods: SUPER, key: "F12".into() }));
        assert_eq!(parse("Super+prtsc").unwrap(), Some(Chord { mods: SUPER, key: "PrintScreen".into() }));
        assert_eq!(parse("").unwrap(), None);
        assert!(parse("Hyper+S").is_err());
        assert!(parse("Ctrl+Foo").is_err());
    }

    #[test]
    fn the_desktops_descriptions_are_put_in_prisms_words() {
        assert_eq!(readable("Press <Control><Alt>s"), "Ctrl+Alt+S");
        assert_eq!(readable("Press <Shift><Control><Alt>t"), "Ctrl+Alt+Shift+T");
        assert_eq!(readable("Appuyer sur <Super>Print"), "Super+PrtSc");
        assert_eq!(readable("<Control>F12"), "Ctrl+F12");
        // Anything else is the desktop's own wording, and stays.
        for other in ["Ctrl+Alt+S", "", "Press <Hyper>s", "Press <Control>s or <Alt>s", "Press <Control>", "a < b"] {
            assert_eq!(readable(other), other);
        }
    }

    #[test]
    fn prism_is_known_by_the_unit_a_launcher_starts_it_in() {
        let user = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/";
        for unit in ["app-gnome-io.github.beroris.Prism-1234.scope", "app-io.github.beroris.Prism@autostart.service", "app-io.github.beroris.Prism-77.scope\n"] {
            assert!(unit_is_prisms(&format!("{user}{unit}")), "{unit}");
        }
        for unit in ["app-org.gnome.Terminal.slice/vte-spawn-1.scope", "app-gnome-org.gnome.Terminal-9.scope", "io.github.beroris.Prism.service", ""] {
            assert!(!unit_is_prisms(&format!("{user}{unit}")), "{unit}");
        }
    }

    #[test]
    fn recorded_keys_read_back_as_the_same_shortcut() {
        let ctrl_alt = Held { ctrl: true, alt: true, ..Held::default() };
        assert_eq!(recorded(ctrl_alt, 's' as u32).unwrap(), "Ctrl+Alt+S");
        assert_eq!(recorded(ctrl_alt, 'S' as u32).unwrap(), "Ctrl+Alt+S", "with Shift or Caps Lock the letter comes capital");
        let all = Held { ctrl: true, alt: true, shift: true, logo: true };
        assert_eq!(recorded(all, 0xFF61).unwrap(), "Ctrl+Alt+Shift+Super+PrintScreen");
        for sym in (0x30..=0x39).chain(0x61..=0x7A).chain(0xFFBE..=0xFFD5).chain(NAMED.iter().map(|(_, _, sym, _)| *sym)) {
            let text = recorded(ctrl_alt, sym).unwrap();
            assert_eq!(parse(&text).unwrap().map(|c| c.keysym()), Some(sym), "{text}");
        }
    }

    #[test]
    fn a_recorded_shortcut_must_leave_typing_alone() {
        let none = Held::default();
        let shift = Held { shift: true, ..Held::default() };
        assert_eq!(recorded(none, 0xFF61).unwrap(), "PrintScreen");
        assert_eq!(recorded(shift, 0xFF61).unwrap(), "Shift+PrintScreen");
        assert_eq!(recorded(none, 0xFFBE + 12).unwrap(), "F13");
        assert!(recorded(none, 's' as u32).is_err());
        assert!(recorded(shift, 's' as u32).is_err(), "Shift+S types a capital S");
        assert!(recorded(none, 0xFFBE).is_err(), "F1 is help in most apps");
        assert!(recorded(Held { ctrl: true, ..Held::default() }, ';' as u32).is_err(), "keys parse can't read back");
    }

    #[test]
    fn the_portal_is_told_keys_in_its_own_words() {
        assert_eq!(parse("Ctrl+Alt+S").unwrap().unwrap().trigger(), "CTRL+ALT+s");
        assert_eq!(parse("Ctrl+Alt+Shift+T").unwrap().unwrap().trigger(), "CTRL+ALT+SHIFT+t");
        assert_eq!(parse("Super+PrintScreen").unwrap().unwrap().trigger(), "LOGO+Print");
        assert_eq!(parse("Ctrl+F5").unwrap().unwrap().trigger(), "CTRL+F5");
        assert_eq!(parse("Ctrl+PageDown").unwrap().unwrap().trigger(), "CTRL+Next");
    }
}
