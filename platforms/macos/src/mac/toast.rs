use std::path::PathBuf;
pub const LIFE_MS: u32 = 3200;
pub enum Click { Open(PathBuf) }
pub fn show_for(_title: &str, _body: &str, _thumb: Option<&prism_core::Image>, _near: Option<prism_core::IRect>, _click: Click, _life: u32) -> bool { false }
