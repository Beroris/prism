//! Things asked of macOS itself: the accent colour, starting at login, and the panels for
//! choosing a file or a folder.

use super::util::ns;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSColor, NSColorSpace, NSOpenPanel, NSSavePanel, NSWindow};
use objc2_foundation::{NSArray, NSURL};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use objc2_uniform_type_identifiers::UTTypePNG;
use prism_core::Rgba;
use std::path::{Path, PathBuf};

/// A system colour as plain sRGB.
pub fn rgba(color: &NSColor) -> Option<Rgba> {
    let color = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(Rgba::rgb(byte(color.redComponent()), byte(color.greenComponent()), byte(color.blueComponent())))
}

/// WCAG relative luminance.
fn luminance(c: Rgba) -> f32 {
    c.luminance()
}

/// `c`, lightened on dark or deepened on light until small text in it reads on Prism's
/// background (4.5:1). The accent colours notes and hints as well as fills.
fn readable(c: Rgba, dark: bool) -> Rgba {
    let (bg, toward) = if dark { (Rgba::rgb(0x1B, 0x1B, 0x1B), 255.0) } else { (Rgba::rgb(0xFF, 0xFF, 0xFF), 0.0) };
    let contrast = |a: Rgba| {
        let (x, y) = (luminance(a), luminance(bg));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    };
    let step = |v: u8, k: f32| (v as f32 + (toward - v as f32) * k).round() as u8;
    (0..=20).map(|i| i as f32 / 20.0).map(|k| Rgba::rgb(step(c.r, k), step(c.g, k), step(c.b, k))).find(|m| contrast(*m) >= 4.5).unwrap_or(c)
}

/// Prism's accent for a dark or light background, as the setting asks. The setting's first
/// choice, which the settings file calls `windows`, is the system's accent colour: here, the
/// one chosen in System Settings, under Appearance.
pub fn accent(choice: prism_core::settings::Accent, dark: bool) -> Rgba {
    use prism_core::settings::Accent;
    let violet = if dark { Rgba::rgb(0x8B, 0x5C, 0xF6) } else { Rgba::rgb(0x7C, 0x3A, 0xED) };
    match choice {
        Accent::Violet => readable(violet, dark),
        Accent::Windows => readable(rgba(&NSColor::controlAccentColor()).unwrap_or(violet), dark),
    }
}

/// Whether Prism starts when the user signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Autostart {
    On,
    Off,
    /// Asked for, and waiting for the user to allow it in System Settings, under General,
    /// Login Items.
    NeedsApproval,
    /// This copy can't be a login item: it isn't running from inside `Prism.app`.
    Unavailable,
}

pub fn autostart() -> Autostart {
    if !super::util::in_app_bundle() {
        return Autostart::Unavailable;
    }
    match unsafe { SMAppService::mainAppService().status() } {
        SMAppServiceStatus::Enabled => Autostart::On,
        SMAppServiceStatus::RequiresApproval => Autostart::NeedsApproval,
        // "Not found" is also what macOS says of an app it has never been asked about, so it
        // counts as off: asking is how it gets found.
        _ => Autostart::Off,
    }
}

/// Add Prism to the user's login items, or take it out. macOS keeps the list: nothing is
/// written anywhere by Prism itself, and removing the app removes the item.
pub fn set_autostart(on: bool) -> Result<(), String> {
    if !super::util::in_app_bundle() {
        return Err("Start at login needs Prism to be run as an app. Open Prism.app instead.".to_string());
    }
    let service = unsafe { SMAppService::mainAppService() };
    let done = unsafe { if on { service.registerAndReturnError() } else { service.unregisterAndReturnError() } };
    match done {
        Ok(()) => Ok(()),
        // Taking out what was never in isn't a failure.
        Err(_) if !on && autostart() != Autostart::On => Ok(()),
        Err(e) => Err(e.localizedDescription().to_string()),
    }
}

/// Open System Settings at General, Login Items.
pub fn open_login_items() {
    unsafe { SMAppService::openSystemSettingsLoginItems() };
}

fn folder_url(dir: &Path) -> objc2::rc::Retained<NSURL> {
    NSURL::fileURLWithPath_isDirectory(&ns(&dir.to_string_lossy()), true)
}

/// Ask where to save a PNG, starting in `dir` with `name` suggested. `above` is a window the
/// panel has to come up in front of, such as the capture surface, which sits over everything.
pub fn save_panel(above: Option<&NSWindow>, dir: &Path, name: &str) -> Option<PathBuf> {
    let mtm = MainThreadMarker::new()?;
    let panel = NSSavePanel::savePanel(mtm);
    panel.setDirectoryURL(Some(&folder_url(dir)));
    panel.setNameFieldStringValue(&ns(&format!("{name}.png")));
    panel.setAllowedContentTypes(&NSArray::from_slice(&[unsafe { UTTypePNG }]));
    panel.setCanCreateDirectories(true);
    if let Some(above) = above {
        panel.setLevel(above.level() + 1);
    }
    // 1 is `NSModalResponseOK`.
    if panel.runModal() != 1 {
        return None;
    }
    panel.URL().and_then(|url| url.path()).map(|path| PathBuf::from(path.to_string()))
}

/// Ask for a folder, starting in `start`.
pub fn pick_folder(start: &Path) -> Option<PathBuf> {
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setCanCreateDirectories(true);
    panel.setAllowsMultipleSelection(false);
    panel.setPrompt(Some(&ns("Choose")));
    panel.setDirectoryURL(Some(&folder_url(start)));
    if panel.runModal() != 1 {
        return None;
    }
    panel.URL().and_then(|url| url.path()).map(|path| PathBuf::from(path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use prism_core::settings::Accent;

    #[test]
    fn the_accent_reads_on_its_background() {
        let on_dark = accent(Accent::Violet, true);
        let on_light = accent(Accent::Violet, false);
        assert!(luminance(on_dark) > luminance(on_light), "lighter on dark, deeper on light");
        // Whatever the system's accent is, it comes out as a colour that can be read.
        let system = accent(Accent::Windows, true);
        assert!((luminance(system) + 0.05) / (luminance(Rgba::rgb(0x1B, 0x1B, 0x1B)) + 0.05) >= 4.4);
    }

    #[test]
    fn a_bare_binary_cannot_start_at_login() {
        // The tests run from `target`, not from inside an app.
        assert_eq!(autostart(), Autostart::Unavailable);
        assert!(set_autostart(true).is_err());
    }
}
