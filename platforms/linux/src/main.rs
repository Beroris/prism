//! Prism for Linux.
//!
//! Built only on Linux. Elsewhere this is an empty program, so that checking the whole
//! workspace on another system still works.

#[cfg(target_os = "linux")]
mod linux;

fn main() {
    #[cfg(target_os = "linux")]
    linux::main();
}
