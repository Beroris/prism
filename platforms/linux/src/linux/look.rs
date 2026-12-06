//! What the desktop says about how things should look: light or dark, the accent colour, and
//! whether things should move. Read from the Settings portal, which every desktop that has
//! portals answers in the same words.

use super::{dbus, portal};
use glib::prelude::*;
use prism_core::Rgba;
use prism_core::settings::Accent;

/// One value from the Settings portal.
fn read(namespace: &str, key: &str) -> Option<glib::Variant> {
    let bus = dbus::session()?;
    let reply = dbus::call(&bus, portal::DESKTOP, portal::OBJECT, "org.freedesktop.portal.Settings", "ReadOne", Some(&(namespace, key).to_variant()), 1500).ok()?;
    reply.child_value(0).as_variant()
}

/// Whether the desktop asks for dark windows.
pub fn dark() -> bool {
    read("org.freedesktop.appearance", "color-scheme").and_then(|v| v.get::<u32>()) == Some(1)
}

/// The accent colour set in the desktop's own settings, where it has one.
fn system_accent() -> Option<Rgba> {
    let (r, g, b) = read("org.freedesktop.appearance", "accent-color")?.get::<(f64, f64, f64)>()?;
    // Out of range is how a desktop says it has none.
    let channel = |v: f64| (0.0..=1.0).contains(&v).then(|| (v * 255.0).round() as u8);
    Some(Rgba::rgb(channel(r)?, channel(g)?, channel(b)?))
}

/// Whether the desktop's setting for animations is on. Off, the overlay jumps into place.
pub fn motion() -> bool {
    read("org.gnome.desktop.interface", "enable-animations").and_then(|v| v.get::<bool>()).unwrap_or(true)
}

/// The colour Prism picks things out in: the desktop's accent, or Prism's own violet.
pub fn accent(choice: Accent, dark: bool) -> Rgba {
    let violet = if dark { Rgba::rgb(0x8B, 0x5C, 0xF6) } else { Rgba::rgb(0x7C, 0x3A, 0xED) };
    match choice {
        Accent::Violet => readable(violet, dark),
        // Called "Windows" in the settings file, which every system shares: the system's accent.
        Accent::Windows => readable(system_accent().unwrap_or(violet), dark),
    }
}

/// `c`, lightened on dark or deepened on light until small text in it reads on Prism's
/// background (4.5:1). The accent colours notes and hints as well as fills.
fn readable(c: Rgba, dark: bool) -> Rgba {
    let (bg, toward) = if dark { (Rgba::rgb(0x1B, 0x1B, 0x1D), 255.0) } else { (Rgba::rgb(0xFF, 0xFF, 0xFF), 0.0) };
    let contrast = |a: Rgba| {
        let (x, y) = (luminance(a), luminance(bg));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    };
    let step = |v: u8, k: f32| (v as f32 + (toward - v as f32) * k).round() as u8;
    (0..=20).map(|i| i as f32 / 20.0).map(|k| Rgba::rgb(step(c.r, k), step(c.g, k), step(c.b, k))).find(|m| contrast(*m) >= 4.5).unwrap_or(c)
}

/// Relative luminance, as WCAG defines it.
fn luminance(c: Rgba) -> f32 {
    let lin = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_accent_too_dark_to_read_is_lightened_and_a_readable_one_is_left() {
        let navy = Rgba::rgb(0x10, 0x20, 0x60);
        let lifted = readable(navy, true);
        assert!(luminance(lifted) > luminance(navy));
        let pale = Rgba::rgb(0xE0, 0xE0, 0xFF);
        assert_eq!(readable(pale, true), pale);
        // On a light background it goes the other way.
        assert!(luminance(readable(pale, false)) < luminance(pale));
    }
}
