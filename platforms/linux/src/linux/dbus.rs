//! The session bus, through GLib's own D-Bus. One connection for the whole app, shared by the
//! tray icon, the portals and notifications.

use gio::prelude::*;
use glib::Variant;
use std::cell::RefCell;

thread_local! {
    static BUS: RefCell<Option<Option<gio::DBusConnection>>> = const { RefCell::new(None) };
}

/// The session bus, or `None` if there isn't one. Asked for once on each thread that needs it;
/// GLib hands every thread the same connection.
pub fn session() -> Option<gio::DBusConnection> {
    BUS.with(|bus| bus.borrow_mut().get_or_insert_with(|| gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()).clone())
}

/// Call a method and wait for its answer, for up to `timeout_ms`.
pub fn call(bus: &gio::DBusConnection, dest: &str, path: &str, iface: &str, method: &str, args: Option<&Variant>, timeout_ms: i32) -> Result<Variant, String> {
    bus.call_sync(Some(dest), path, iface, method, args, None, gio::DBusCallFlags::NONE, timeout_ms, gio::Cancellable::NONE).map_err(|e| e.message().to_string())
}

/// Read one property of an object.
pub fn property(bus: &gio::DBusConnection, dest: &str, path: &str, iface: &str, name: &str) -> Option<Variant> {
    let reply = call(bus, dest, path, "org.freedesktop.DBus.Properties", "Get", Some(&(iface, name).to_variant()), 2000).ok()?;
    reply.child_value(0).as_variant()
}

/// Whether a name has an owner on the bus right now.
pub fn name_has_owner(bus: &gio::DBusConnection, name: &str) -> bool {
    call(bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", Some(&(name,).to_variant()), 2000)
        .ok()
        .and_then(|reply| reply.child_value(0).get::<bool>())
        .unwrap_or(false)
}

/// An `a{sv}` from pairs.
pub fn dict(entries: &[(&str, Variant)]) -> Variant {
    let dict = glib::VariantDict::new(None);
    for (key, value) in entries {
        dict.insert_value(key, value);
    }
    dict.end()
}
