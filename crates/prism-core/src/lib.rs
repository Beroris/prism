//! Platform-neutral core of the screenshot tool: the annotation document, rendering, pixel
//! operations, file naming and settings. It makes no OS calls; hosts own all of that. The only
//! threads it starts are the ones that share out work on a big picture, and they're done before
//! the call returns.

pub mod color;
pub mod doc;
pub mod geom;
pub mod icon;
pub mod import;
pub mod image;
pub mod naming;
pub mod render;
pub mod report;
pub mod settings;
pub mod snap;
pub mod steady;
pub mod update;

pub use color::Rgba;
pub use doc::{Doc, Shape, Style, Tool};
pub use geom::{FRect, IRect, Pt};
pub use image::Image;
