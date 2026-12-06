//! What kind of session this is: Wayland or X11, and which desktop. Decided once, from the
//! environment the session set up.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Wayland,
    X11,
    /// Neither: started from a console or a service with no display. Nothing can be captured.
    None,
}

fn set(var: &str) -> bool {
    std::env::var_os(var).is_some_and(|v| !v.is_empty())
}

/// The display server Prism talks to. `PRISM_DISPLAY=x11` or `wayland` picks one by hand,
/// which is for trying the X11 side out inside a Wayland session.
pub fn display() -> Display {
    static FOUND: OnceLock<Display> = OnceLock::new();
    *FOUND.get_or_init(|| match std::env::var("PRISM_DISPLAY").as_deref() {
        Ok("x11") if set("DISPLAY") => Display::X11,
        Ok("wayland") if set("WAYLAND_DISPLAY") => Display::Wayland,
        _ if set("WAYLAND_DISPLAY") => Display::Wayland,
        _ if set("DISPLAY") => Display::X11,
        _ => Display::None,
    })
}

/// Whether X11 apps can run here: an X11 session, or XWayland in a Wayland one.
pub fn has_x11() -> bool {
    set("DISPLAY")
}

/// The desktop's names as it gives them, most specific first: "ubuntu:GNOME" is Ubuntu's GNOME.
pub fn desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').filter(|d| !d.is_empty()).map(str::to_string).collect()
}

pub fn is_desktop(name: &str) -> bool {
    desktops().iter().any(|d| d.eq_ignore_ascii_case(name))
}

/// The desktop's name for people: "GNOME", "KDE Plasma", or whatever it calls itself.
pub fn desktop_name() -> String {
    let all = desktops();
    match all.last().map(String::as_str) {
        Some("KDE") => "KDE Plasma".to_string(),
        Some(name) => name.to_string(),
        None => "this desktop".to_string(),
    }
}

/// One line for the crash file: "GNOME on Wayland".
pub fn describe() -> String {
    let on = match display() {
        Display::Wayland => "Wayland",
        Display::X11 => "X11",
        Display::None => "no display",
    };
    format!("{} on {on}", desktop_name())
}

/// The distribution's `ID` and `ID_LIKE` from os-release, for saying how to install something.
pub fn distro_ids() -> Vec<String> {
    let text = std::fs::read_to_string("/etc/os-release").or_else(|_| std::fs::read_to_string("/usr/lib/os-release")).unwrap_or_default();
    ids_from(&text)
}

fn ids_from(os_release: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for key in ["ID=", "ID_LIKE="] {
        for line in os_release.lines() {
            if let Some(value) = line.strip_prefix(key) {
                ids.extend(value.trim_matches('"').split_whitespace().map(str::to_string));
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_distribution_is_known_by_its_own_name_and_what_it_is_like() {
        assert_eq!(ids_from("NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n"), ["ubuntu", "debian"]);
        assert_eq!(ids_from("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n"), ["opensuse-tumbleweed", "opensuse", "suse"]);
        assert!(ids_from("").is_empty());
    }
}
