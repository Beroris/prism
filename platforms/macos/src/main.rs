//! Prism for macOS.
//!
//! Built only on macOS. Elsewhere this is an empty program, so that checking the whole
//! workspace on another system still works.

#[cfg(target_os = "macos")]
mod mac;

fn main() {
    #[cfg(target_os = "macos")]
    mac::main();
}
