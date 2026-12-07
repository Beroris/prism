//! Quiet confirmations: the desktop's own notifications, with the capture as the picture and a
//! click that shows the file. Sent straight to the notification service on the session bus.

use super::dbus;
use super::util::{APP_ID, APP_NAME};
use gio::prelude::*;
use glib::Variant;
use prism_core::Image;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// What clicking a notification does.
pub enum Click {
    None,
    /// Show the file in the file manager.
    Reveal(PathBuf),
    /// Open the file.
    Open(PathBuf),
    /// Something of the app's own, with a name for its button.
    Run(&'static str, Box<dyn FnOnce()>),
}

thread_local! {
    /// The notification that's up, to be replaced by the next one rather than piling up.
    static LAST: Cell<u32> = const { Cell::new(0) };
    /// What a click on each notification still up does.
    static CLICKS: RefCell<Vec<(u32, Click)>> = const { RefCell::new(Vec::new()) };
    /// Listening for clicks, from the first notification that has one.
    static LISTENING: RefCell<Vec<gio::SignalSubscription>> = const { RefCell::new(Vec::new()) };
}

/// A capture made small enough for a notification, keeping its shape. Averaged down, so thin
/// lines and text stay readable.
pub fn thumbnail(img: &Image, max_w: u32, max_h: u32) -> Image {
    if img.w == 0 || img.h == 0 {
        return Image::new(1, 1);
    }
    let scale = (max_w as f32 / img.w as f32).min(max_h as f32 / img.h as f32).min(1.0);
    let (w, h) = (((img.w as f32 * scale).round() as u32).max(1), ((img.h as f32 * scale).round() as u32).max(1));
    if (w, h) == (img.w, img.h) {
        return img.clone();
    }
    let mut out = Image::new(w, h);
    let stride = img.stride();
    for y in 0..h {
        let (y0, y1) = ((y as u64 * img.h as u64 / h as u64) as usize, (((y as u64 + 1) * img.h as u64).div_ceil(h as u64) as usize).min(img.h as usize));
        for x in 0..w {
            let (x0, x1) = ((x as u64 * img.w as u64 / w as u64) as usize, (((x as u64 + 1) * img.w as u64).div_ceil(w as u64) as usize).min(img.w as usize));
            let mut sum = [0u32; 4];
            for row in y0..y1 {
                for px in img.data[row * stride + x0 * 4..row * stride + x1 * 4].chunks_exact(4) {
                    for c in 0..4 {
                        sum[c] += px[c] as u32;
                    }
                }
            }
            let n = (((y1 - y0) * (x1 - x0)) as u32).max(1);
            let at = (y as usize * w as usize + x as usize) * 4;
            for (c, total) in sum.iter().enumerate() {
                out.data[at + c] = (total / n) as u8;
            }
        }
    }
    out
}

/// A picture as the notification service takes it: plain RGB, row after row.
fn picture(img: &Image) -> Variant {
    let mut rgb = Vec::with_capacity(img.w as usize * img.h as usize * 3);
    for px in img.data.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    (img.w as i32, img.h as i32, img.w as i32 * 3, false, 8i32, 3i32, rgb).to_variant()
}

/// Prism's own icon, for a notification with no capture to show.
fn icon() -> Variant {
    let icon = prism_core::icon::render_rgba(96);
    let rgba: Vec<u8> = icon.pixels().iter().flat_map(|p| {
        let c = p.demultiply();
        [c.red(), c.green(), c.blue(), c.alpha()]
    }).collect();
    (96i32, 96i32, 96i32 * 4, true, 8i32, 4i32, rgba).to_variant()
}

fn listen(bus: &gio::DBusConnection) {
    LISTENING.with(|listening| {
        let mut listening = listening.borrow_mut();
        if !listening.is_empty() {
            return;
        }
        let invoked = bus.subscribe_to_signal(Some(SERVICE), Some(SERVICE), Some("ActionInvoked"), Some(PATH), None, gio::DBusSignalFlags::NONE, |signal| {
            let Some((id, _action)) = signal.parameters.get::<(u32, String)>() else { return };
            let click = CLICKS.with(|clicks| {
                let mut clicks = clicks.borrow_mut();
                clicks.iter().position(|(of, _)| *of == id).map(|at| clicks.remove(at).1)
            });
            let _ = super::crash::guard(|| match click {
                Some(Click::Reveal(file)) => super::util::reveal(&file),
                Some(Click::Open(file)) => super::util::open_path(&file),
                Some(Click::Run(_, work)) => work(),
                Some(Click::None) | None => {}
            });
            super::crash::report_caught();
        });
        let closed = bus.subscribe_to_signal(Some(SERVICE), Some(SERVICE), Some("NotificationClosed"), Some(PATH), None, gio::DBusSignalFlags::NONE, |signal| {
            let Some((id, _reason)) = signal.parameters.get::<(u32, u32)>() else { return };
            // Dropped a moment later rather than here: a click's "invoked" and "closed" come
            // one after the other, in either order.
            glib::idle_add_local_once(move || CLICKS.with(|clicks| clicks.borrow_mut().retain(|(of, _)| *of != id)));
        });
        listening.push(invoked);
        listening.push(closed);
    });
}

/// Put up a notification, in place of the last one. `important` ones stay in the desktop's list
/// until they're dealt with; the rest come and go. Returns whether the desktop took it.
pub fn show(title: &str, body: &str, thumb: Option<&Image>, click: Click, important: bool) -> bool {
    let Some(bus) = dbus::session() else { return false };
    let mut actions: Vec<&str> = Vec::new();
    match &click {
        Click::None => {}
        Click::Reveal(_) => actions.extend(["default", "Show in folder", "reveal", "Show in folder"]),
        Click::Open(_) => actions.extend(["default", "Open", "open", "Open"]),
        Click::Run(label, _) => actions.extend(["default", *label, "run", *label]),
    }
    if !actions.is_empty() {
        listen(&bus);
    }
    let hints = dbus::dict(&[
        ("desktop-entry", APP_ID.to_variant()),
        ("image-data", thumb.map(picture).unwrap_or_else(icon)),
        ("transient", (!important).to_variant()),
        ("suppress-sound", (!important).to_variant()),
        ("urgency", 1u8.to_variant()),
    ]);
    let args = Variant::tuple_from_iter([
        APP_NAME.to_variant(),
        LAST.get().to_variant(),
        APP_ID.to_variant(),
        title.to_variant(),
        // Bodies are marked up on most desktops: what's said here is plain text.
        glib::markup_escape_text(body).as_str().to_variant(),
        actions.to_variant(),
        hints,
        (-1i32).to_variant(),
    ]);
    let Ok(reply) = dbus::call(&bus, SERVICE, PATH, SERVICE, "Notify", Some(&args), 3000) else { return false };
    let Some((id,)) = reply.get::<(u32,)>() else { return false };
    LAST.set(id);
    CLICKS.with(|clicks| {
        let mut clicks = clicks.borrow_mut();
        clicks.retain(|(of, _)| *of != id);
        if !matches!(click, Click::None) {
            clicks.push((id, click));
        }
        // A desktop that never says a notification closed mustn't make this grow for ever.
        let extra = clicks.len().saturating_sub(16);
        clicks.drain(..extra);
    });
    true
}

/// Take the notification that's up off the screen, so it isn't in the next capture.
pub fn close() {
    let id = LAST.get();
    if id == 0 {
        return;
    }
    if let Some(bus) = dbus::session() {
        let _ = dbus::call(&bus, SERVICE, PATH, SERVICE, "CloseNotification", Some(&(id,).to_variant()), 1000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thumbnail_keeps_the_shape_and_fits() {
        let mut img = Image::new(400, 100);
        img.data.fill(200);
        let small = thumbnail(&img, 240, 150);
        assert_eq!((small.w, small.h), (240, 60));
        assert!(small.data.iter().all(|v| *v == 200), "averaging one colour gives that colour");
        // Already small enough: as it is.
        assert_eq!(thumbnail(&Image::new(20, 10), 240, 150).w, 20);
        // A sliver still has a pixel.
        assert_eq!(thumbnail(&Image::new(4000, 2), 240, 150).h, 1);
    }

    #[test]
    fn a_picture_is_plain_rgb() {
        let img = Image::from_bgra(1, 1, vec![10, 20, 30, 255]).unwrap();
        let (w, h, stride, alpha, bits, channels, data) = picture(&img).get::<(i32, i32, i32, bool, i32, i32, Vec<u8>)>().unwrap();
        assert_eq!((w, h, stride, alpha, bits, channels), (1, 1, 3, false, 8, 3));
        assert_eq!(data, [30, 20, 10]);
    }
}
