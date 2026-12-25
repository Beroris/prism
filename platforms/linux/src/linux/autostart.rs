//! "Start Prism when I sign in": a desktop entry in the user's autostart folder, which every
//! desktop reads. It's a file of the user's own, so turning the setting off removes it.

use super::util::{APP_ID, APP_NAME, config_home, exe, quote, write_atomic};
use std::path::PathBuf;

fn entry_path() -> PathBuf {
    config_home().join("autostart").join(format!("{APP_ID}.desktop"))
}

/// What the entry says. `--background` starts Prism without opening anything.
fn entry_text(program: &str) -> String {
    format!("[Desktop Entry]\nType=Application\nName={APP_NAME}\nComment=Screenshots and annotation\nExec={program} --background\nIcon={APP_ID}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n")
}

/// Whether Prism starts at sign-in: the entry is there, and isn't switched off by hand.
pub fn enabled() -> bool {
    std::fs::read_to_string(entry_path()).is_ok_and(|text| !text.lines().any(|line| line.trim() == "Hidden=true" || line.trim() == "X-GNOME-Autostart-enabled=false"))
}

pub fn set(on: bool) -> Result<(), String> {
    let path = entry_path();
    if !on {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Can't remove {}: {e}", path.display())),
        };
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("Can't create {}: {e}", folder.display()))?;
    }
    write_atomic(&path, entry_text(&quote(&exe().to_string_lossy())).as_bytes()).map_err(|e| format!("Can't write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_starts_prism_quietly() {
        let text = entry_text("\"/opt/My Apps/prism\"");
        assert!(text.starts_with("[Desktop Entry]\n"));
        assert!(text.contains("\nExec=\"/opt/My Apps/prism\" --background\n"));
    }
}
