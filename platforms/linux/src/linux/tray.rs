//! The tray icon.

pub enum Choice {
    Region,
    Screen,
    Text,
    OpenFolder,
    Settings,
    Quit,
    /// A click on the icon itself.
    Activate,
}

pub struct Tray;

pub fn add(_tip: &str, _hotkeys: [String; 3], _on_choice: impl Fn(Choice) + 'static) -> Option<Tray> {
    None
}

impl Tray {
    pub fn update(&self, _tip: &str, _hotkeys: [String; 3]) {}
    pub fn remove(self) {}
}
