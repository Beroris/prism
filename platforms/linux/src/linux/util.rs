//! Where Prism keeps its files, and small helpers the rest of the app shares.

use gio::prelude::*;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "Prism";
/// The name Prism goes by on the session bus, in its desktop entry and to the portals.
pub const APP_ID: &str = "io.github.beroris.Prism";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// An XDG base folder: the variable if it holds an absolute path, as the spec asks, or the
/// default under the home folder.
fn xdg(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(default))
}

/// `$XDG_CONFIG_HOME`, where the settings and the autostart entry go.
pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

/// The folder for `settings.json` and `crash.txt`. Not made here: see [`data_dir`].
pub fn data_dir_path() -> PathBuf {
    config_home().join("prism")
}

/// [`data_dir_path`], made if it isn't there.
pub fn data_dir() -> PathBuf {
    let dir = data_dir_path();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

/// Where a capture is put when nowhere else will take it: `$XDG_DATA_HOME/prism`.
pub fn spare_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("prism").join("Unsaved captures")
}

/// The socket a second start hands its command over on, and the lock that says who's first.
/// In `$XDG_RUNTIME_DIR`, which is the user's own and is cleared when they sign out, or beside
/// the settings where a session has none. Never in `/tmp`, where another user could be there
/// first.
pub fn runtime_dir() -> PathBuf {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute()) {
        Some(run) => run.join("prism"),
        None => data_dir_path().join("run"),
    };
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// `Screenshots` under the XDG pictures folder, which is also where the desktop's own
/// screenshot tool saves.
pub fn default_save_dir() -> PathBuf {
    glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(|| home().join("Pictures")).join("Screenshots")
}

/// Now, in local time, for file names and the crash file.
pub fn now_stamp() -> prism_core::naming::Stamp {
    use prism_core::naming::Stamp;
    match glib::DateTime::now_local() {
        Ok(t) => Stamp { year: t.year() as u16, month: t.month() as u8, day: t.day_of_month() as u8, hour: t.hour() as u8, minute: t.minute() as u8, second: t.second() as u8 },
        Err(_) => Stamp { year: 1970, month: 1, day: 1, hour: 0, minute: 0, second: 0 },
    }
}

/// Replace `path` with `bytes`, all of it or none of it: written to a file of its own beside
/// it first, then renamed over it, which the kernel does in one step.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// A line for whoever started Prism from a terminal. Nothing is kept: there's no log file. The
/// terminal may have been closed since, which `eprintln!` would panic over.
pub fn log(msg: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "prism: {msg}");
}

/// A folder as someone typed it in Settings: `~` is the home folder, and one that doesn't say
/// where it starts is in there too. Taken as it stands it would depend on where Prism was
/// started from.
pub fn typed_folder(text: &str) -> PathBuf {
    let text = text.trim();
    match text.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().join(rest.trim_start_matches('/')),
        // An absolute path stays as it is.
        _ => home().join(text),
    }
}

/// The program to start for "Prism": the AppImage if that's what's running, or this binary.
pub fn exe() -> PathBuf {
    std::env::var_os("APPIMAGE").map(PathBuf::from).unwrap_or_else(own_binary)
}

/// This binary. Once an upgrade has put a new one in its place, the kernel calls the one that's
/// running "/usr/bin/prism (deleted)": the new one is where it was.
pub fn own_binary() -> PathBuf {
    std::env::current_exe().map(|path| without_deleted(&path)).unwrap_or_else(|_| PathBuf::from("prism"))
}

fn without_deleted(path: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    match bytes.strip_suffix(b" (deleted)") {
        Some(there) if !path.exists() => PathBuf::from(std::ffi::OsStr::from_bytes(there)),
        _ => path.to_path_buf(),
    }
}

/// The command to type or bind for `arg` ("--region"), as short as will work: `prism` if
/// that's this program on the PATH, or the full path otherwise.
pub fn command_line(arg: &str) -> String {
    let exe = exe();
    let on_path = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| std::fs::canonicalize(dir.join("prism")).ok().is_some_and(|found| std::fs::canonicalize(&exe).ok() == Some(found)))
    });
    let program = if on_path { "prism".to_string() } else { quote(&exe.to_string_lossy()) };
    if arg.is_empty() { program } else { format!("{program} {arg}") }
}

/// Quoted for a shell or a desktop entry's Exec line, if it needs to be.
pub fn quote(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        return text.to_string();
    }
    let mut out = String::from("\"");
    for c in text.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Open a file or folder with the desktop's own app for it.
pub fn open_path(target: &Path) {
    let uri = gio::File::for_path(target).uri();
    if gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE).is_err() {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn().map(reap);
    }
}

/// Show a file in the file manager, selected. Falls back to opening its folder.
pub fn reveal(file: &Path) {
    let uri = gio::File::for_path(file).uri();
    let shown = super::dbus::session().is_some_and(|bus| {
        let args = (vec![uri.as_str()], "").to_variant();
        bus.call_sync(Some("org.freedesktop.FileManager1"), "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1", "ShowItems", Some(&args), None, gio::DBusCallFlags::NONE, 3000, gio::Cancellable::NONE)
            .is_ok()
    });
    if !shown && let Some(folder) = file.parent() {
        open_path(folder);
    }
}

/// Wait for a child on a thread of its own, so it doesn't stay behind as a zombie.
pub fn reap(mut child: std::process::Child) {
    let _ = std::thread::Builder::new().name("prism-child".into()).spawn(move || {
        let _ = child.wait();
    });
}


#[cfg(test)]
pub mod tests {
    use super::*;

    /// A folder of a test's own, emptied first and removed when the test is done.
    pub struct Folder(pub PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("prism-linux-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_is_replaced_whole_and_nothing_is_left_beside_it() {
        let folder = Folder::new("atomic");
        let path = folder.0.join("settings.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let names: Vec<_> = std::fs::read_dir(&folder.0).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["settings.json"]);
        // Nowhere to write: the error comes back, and still nothing is left behind.
        assert!(write_atomic(&folder.0.join("no such folder").join("x"), b"x").is_err());
    }

    #[test]
    fn a_folder_typed_in_settings_is_found_from_home() {
        assert_eq!(typed_folder("~"), home());
        assert_eq!(typed_folder(" ~/Pictures/Shots "), home().join("Pictures/Shots"));
        assert_eq!(typed_folder("Pictures/Shots"), home().join("Pictures/Shots"));
        assert_eq!(typed_folder("/srv/shots"), PathBuf::from("/srv/shots"));
        // Only a tilde on its own names the home folder: this is some other folder's name.
        assert_eq!(typed_folder("~shots"), home().join("~shots"));
    }

    #[test]
    fn a_binary_replaced_by_an_upgrade_is_found_where_it_was() {
        assert_eq!(without_deleted(Path::new("/usr/bin/prism (deleted)")), PathBuf::from("/usr/bin/prism"));
        assert_eq!(without_deleted(Path::new("/usr/bin/prism")), PathBuf::from("/usr/bin/prism"));
        // One that really is called that.
        let folder = Folder::new("deleted");
        let odd = folder.0.join("prism (deleted)");
        std::fs::write(&odd, b"").unwrap();
        assert_eq!(without_deleted(&odd), odd);
    }

    #[test]
    fn a_path_with_a_space_is_quoted() {
        assert_eq!(quote("/usr/bin/prism"), "/usr/bin/prism");
        assert_eq!(quote("/home/me/My Apps/prism"), "\"/home/me/My Apps/prism\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
    }
}
