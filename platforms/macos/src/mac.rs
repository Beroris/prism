//! The macOS app. The pieces so far; the app that puts them together comes next.
// Which AppKit calls the bindings mark unsafe changes from one version of them to the next.
#![allow(unused_unsafe)]
#![allow(dead_code)]

mod capture;
mod clipboard;
mod crash;
mod hotkey;
mod ocr;
mod pixels;
mod text;
mod toast;
mod util;

pub fn main() {
    crash::install();
}
