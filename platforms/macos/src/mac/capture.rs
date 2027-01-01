//! Grabbing the screen, and the display and window rectangles the overlay snaps to.
//!
//! Capture goes through ScreenCaptureKit's screenshot call, one display at a time, asked for in
//! sRGB so that a saved PNG looks the same everywhere. It needs the Screen Recording permission,
//! which only the user can give: see [`has_permission`].
//!
//! # Desktop pixels
//!
//! macOS lays displays out in points, and each display has its own number of pixels per point.
//! Everything here is in **desktop pixels** instead, so a capture is exact on the display it's
//! taken from. A display's rectangle in desktop pixels ([`Display::pixels`]) has its real size
//! in pixels, and sits at its position in points multiplied by the largest scale of any display
//! connected. With one display, or several at the same scale (nearly every desk), that is simply
//! the desktop in pixels. With a Retina display beside a non-Retina one, the non-Retina display
//! keeps its real pixels and leaves a gap after it. Rectangles never overlap, so a point in
//! desktop pixels is on one display or none.

use super::standin;
use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGEvent, CGGetActiveDisplayList, CGImage,
    CGImageAlphaInfo, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, CGWindowListCopyWindowInfo, CGWindowListOption, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{SCCaptureResolutionType, SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration, SCWindow};
use prism_core::{IRect, Image};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

/// One display.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    /// The system's number for it (`CGDirectDisplayID`).
    pub id: u32,
    /// Where it is on the desktop in points, with (0, 0) at the top-left of the main display
    /// and y going down. Window positions and the pointer come in these.
    pub frame: IRect,
    /// Pixels per point: 2 on a Retina display, 1 otherwise.
    pub scale: f32,
    /// The display in desktop pixels (see the top of this file). Its size is the display's real
    /// size in pixels.
    pub pixels: IRect,
}

impl Display {
    /// A rectangle in points anywhere on the desktop, in desktop pixels as this display sees
    /// it. Part of it may fall outside the display.
    pub fn to_pixels(&self, points: IRect) -> IRect {
        let s = self.scale;
        let x = ((points.x - self.frame.x) as f32 * s).round() as i32 + self.pixels.x;
        let y = ((points.y - self.frame.y) as f32 * s).round() as i32 + self.pixels.y;
        IRect::new(x, y, (points.w as f32 * s).round() as i32, (points.h as f32 * s).round() as i32)
    }

    /// A point in desktop pixels on this display, in points on the desktop.
    pub fn to_points(&self, x: i32, y: i32) -> (f64, f64) {
        let s = self.scale as f64;
        (self.frame.x as f64 + (x - self.pixels.x) as f64 / s, self.frame.y as f64 + (y - self.pixels.y) as f64 / s)
    }
}

/// Lay displays out in desktop pixels, from their frames in points and their scales.
fn lay_out(found: &[(u32, IRect, f32)]) -> Vec<Display> {
    let largest = found.iter().map(|(_, _, scale)| *scale).fold(1.0f32, f32::max);
    found
        .iter()
        .map(|&(id, frame, scale)| {
            let at = |v: i32| (v as f32 * largest).round() as i32;
            let size = |v: i32| (v as f32 * scale).round() as i32;
            Display { id, frame, scale, pixels: IRect::new(at(frame.x), at(frame.y), size(frame.w), size(frame.h)) }
        })
        .collect()
}

/// Every display that's showing the desktop, the main one first.
pub fn displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    unsafe {
        CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count);
    }
    let found: Vec<(u32, IRect, f32)> = ids[..count as usize]
        .iter()
        .map(|&id| {
            let bounds = CGDisplayBounds(id);
            let frame = IRect::new(bounds.origin.x.round() as i32, bounds.origin.y.round() as i32, bounds.size.width.round() as i32, bounds.size.height.round() as i32);
            let mode = CGDisplayCopyDisplayMode(id);
            let wide = mode.as_deref().map(|mode| CGDisplayMode::pixel_width(Some(mode))).unwrap_or(0);
            let scale = if frame.w > 0 && wide > 0 { (wide as f32 / frame.w as f32).round().clamp(1.0, 4.0) } else { 1.0 };
            (id, frame, scale)
        })
        .filter(|(_, frame, _)| !frame.is_empty())
        .collect();
    lay_out(&found)
}

/// The display a point in desktop pixels is on.
#[cfg(test)]
pub fn display_at(all: &[Display], x: i32, y: i32) -> Option<&Display> {
    all.iter().find(|d| d.pixels.contains(x, y))
}

/// The display that holds most of a rectangle in desktop pixels.
pub fn display_of(all: &[Display], rect: IRect) -> Option<&Display> {
    all.iter().map(|d| (d, d.pixels.intersect(&rect))).filter(|(_, part)| !part.is_empty()).max_by_key(|(_, part)| part.w as i64 * part.h as i64).map(|(d, _)| d)
}

/// Where the pointer is, in points on the desktop.
pub fn pointer() -> (f64, f64) {
    let at = CGEvent::new(None).map(|event| CGEvent::location(Some(&event))).unwrap_or(CGPoint { x: 0.0, y: 0.0 });
    (at.x, at.y)
}

/// The display the pointer is on, or the main one.
pub fn display_under_pointer() -> Option<Display> {
    let all = displays();
    let (x, y) = pointer();
    all.iter().find(|d| d.frame.contains(x.floor() as i32, y.floor() as i32)).or(all.first()).cloned()
}

/// Ordinary windows of other apps that are on the screen now, front to back. The menu bar, the
/// Dock, the desktop and Prism's own windows are left out. This needs no permission: macOS gives
/// out where windows are, only not what's in them or what they're called. Each is where the
/// window is, in points on the desktop.
pub fn windows_front_to_back() -> Vec<IRect> {
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements, 0) else { return Vec::new() };
    // A CFArray of CFDictionaries, which are NSArray and NSDictionary under another name.
    let list: &NSArray<NSDictionary<NSString, AnyObject>> = unsafe { &*(CFRetained::as_ptr(&list).as_ptr() as *const NSArray<NSDictionary<NSString, AnyObject>>) };
    let me = std::process::id() as i32;
    let mut out = Vec::with_capacity(64);
    for entry in list.iter() {
        let value = |key: &str| entry.objectForKey(&NSString::from_str(key));
        let number = |key: &str| value(key).and_then(|v| v.downcast::<NSNumber>().ok()).map(|n| n.as_f64());
        // Layer 0 is where apps' own windows live. Above it are the menu bar, the Dock and
        // things floating over everything.
        if number("kCGWindowLayer") != Some(0.0) || number("kCGWindowAlpha").is_some_and(|alpha| alpha < 0.01) {
            continue;
        }
        let pid = number("kCGWindowOwnerPID").unwrap_or(0.0) as i32;
        if pid == me {
            continue;
        }
        let Some(bounds) = value("kCGWindowBounds").and_then(|v| v.downcast::<NSDictionary>().ok()) else { continue };
        let side = |key: &str| {
            bounds.objectForKey(&NSString::from_str(key)).and_then(|v| v.downcast::<NSNumber>().ok()).map(|n| n.as_f64().round() as i32).unwrap_or(0)
        };
        let frame = IRect::new(side("X"), side("Y"), side("Width"), side("Height"));
        if frame.w >= 8 && frame.h >= 8 {
            out.push(frame);
        }
    }
    out
}

/// The windows that are at least partly on `display`, front to back, in desktop pixels. A
/// window that runs off the display keeps its whole rectangle.
pub fn windows_on(display: &Display) -> Vec<IRect> {
    windows_front_to_back().into_iter().filter(|w| !w.intersect(&display.frame).is_empty()).map(|w| display.to_pixels(w)).collect()
}

// --- Permission -------------------------------------------------------------------------------

/// Set once macOS has actually handed over something only the permission allows.
static SEEN_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether Prism may record the screen. Without it macOS hands back the desktop picture and
/// nothing else, or refuses.
pub fn has_permission() -> bool {
    standin::on() || CGPreflightScreenCaptureAccess() || SEEN_ALLOWED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Look again, the thorough way: ask ScreenCaptureKit for what can be captured, which it only
/// gives out with the permission. macOS can go on answering the quick question above with what
/// was true when Prism started, so this is how a permission given while Prism runs is noticed.
/// The very first time, asking makes macOS show its own prompt, so this is only for after the
/// user has been sent to System Settings.
pub fn look_for_permission() -> bool {
    if has_permission() {
        return true;
    }
    let allowed = shareable().is_ok();
    if allowed {
        SEEN_ALLOWED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    allowed
}

/// Ask macOS for the permission. The first time, macOS shows its own prompt and adds Prism to
/// the Screen Recording list, switched off. After that it does nothing: the switch in System
/// Settings is the only way.
pub fn request_permission() -> bool {
    CGRequestScreenCaptureAccess()
}

/// Open System Settings at Privacy & Security, Screen Recording.
pub fn open_permission_settings() {
    super::util::open_url("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture");
}

// --- Capture ----------------------------------------------------------------------------------

/// Why a capture didn't happen.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// Prism isn't allowed to record the screen.
    NoPermission,
    /// The rectangle isn't on any display.
    NoDisplay,
    /// macOS refused or didn't answer, in its own words.
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoPermission => write!(f, "Prism isn't allowed to record the screen."),
            Error::NoDisplay => write!(f, "That part of the desktop isn't on a display."),
            Error::Failed(why) => write!(f, "{why}"),
        }
    }
}

/// Something ScreenCaptureKit handed over on one of its own threads. Its content, displays and
/// windows are read-only snapshots, which is what makes carrying them across safe.
struct Carried<T>(T);
unsafe impl<T> Send for Carried<T> {}

/// How long to wait for ScreenCaptureKit. It answers in tens of milliseconds, or not at all
/// when the window server is in trouble, and then the capture is given up rather than hung on.
const PATIENCE: Duration = Duration::from_secs(4);

/// The error macOS gives when the user hasn't allowed screen recording (`SCStreamErrorUserDeclined`).
const USER_DECLINED: isize = -3801;

fn error_from(error: *mut NSError) -> Error {
    match unsafe { error.as_ref() } {
        Some(e) if e.code() == USER_DECLINED => Error::NoPermission,
        Some(e) => Error::Failed(e.localizedDescription().to_string()),
        None => Error::Failed("macOS gave no reason.".to_string()),
    }
}

/// What can be captured right now: displays, and windows to leave out.
fn shareable() -> Result<Retained<SCShareableContent>, Error> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        let answer = match unsafe { Retained::retain(content) } {
            Some(content) => Ok(Carried(content)),
            None => Err(error_from(error)),
        };
        let _ = tx.send(answer);
    });
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(false, true, &done);
    }
    match rx.recv_timeout(PATIENCE) {
        Ok(answer) => answer.map(|carried| carried.0),
        Err(_) => Err(Error::Failed("macOS didn't answer in time.".to_string())),
    }
}

/// The displays ScreenCaptureKit last described, kept so that a capture with nothing to leave
/// out doesn't have to ask again: asking lists every window on the system, which takes longer
/// than the capture itself.
static KNOWN: Mutex<Vec<(u32, Carried<Retained<SCDisplay>>)>> = Mutex::new(Vec::new());
/// Prism's own windows that must not show up in captures: the capture surface and the popups.
static LEFT_OUT: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Keep one of Prism's windows, by its window number, out of every capture from now on.
pub fn leave_out(window: u32) {
    let mut list = LEFT_OUT.lock().unwrap_or_else(|e| e.into_inner());
    if !list.contains(&window) {
        list.push(window);
    }
}

/// The window is gone, or may be captured again.
pub fn stop_leaving_out(window: u32) {
    LEFT_OUT.lock().unwrap_or_else(|e| e.into_inner()).retain(|id| *id != window);
}

/// What ScreenCaptureKit calls `display`, and those of Prism's windows to leave out.
fn target(display: u32) -> Result<(Retained<SCDisplay>, Retained<NSArray<SCWindow>>), Error> {
    let left_out = LEFT_OUT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if left_out.is_empty() {
        let known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, found)) = known.iter().find(|(id, _)| *id == display) {
            return Ok((found.0.clone(), NSArray::new()));
        }
    }
    let content = shareable()?;
    let all = unsafe { content.displays() };
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    *known = all.iter().map(|d| (unsafe { d.displayID() }, Carried(d))).collect();
    let found = known.iter().find(|(id, _)| *id == display).map(|(_, d)| d.0.clone()).ok_or(Error::NoDisplay)?;
    let windows: Vec<Retained<SCWindow>> = unsafe { content.windows() }.iter().filter(|w| left_out.contains(&unsafe { w.windowID() })).collect();
    Ok((found, NSArray::from_retained_slice(&windows)))
}

/// Forget what ScreenCaptureKit said about the displays. Call when they change.
pub fn displays_changed() {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// A display made ready to be captured, with Prism's own windows as they were at that moment
/// left out. Making one is the slow part of a capture when there are windows to leave out, so
/// a capture surface that samples the screen as the pointer moves makes one and keeps it.
pub struct Ready {
    display: Display,
    /// `None` for a made-up screen, which macOS isn't asked for.
    filter: Option<Retained<SCContentFilter>>,
}

/// Get `display` ready to be captured. Fails without the Screen Recording permission.
pub fn ready(display: &Display) -> Result<Ready, Error> {
    if !has_permission() {
        return Err(Error::NoPermission);
    }
    if standin::on() {
        return Ok(Ready { display: display.clone(), filter: None });
    }
    let (sc_display, left_out) = target(display.id)?;
    let filter = unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &sc_display, &left_out) };
    Ok(Ready { display: display.clone(), filter: Some(filter) })
}

impl Ready {
    /// Capture part of the display. `part` is in the display's own pixels, from its top-left.
    pub fn grab(&self, part: IRect, with_cursor: bool) -> Result<Image, Error> {
        let part = part.intersect(&IRect::new(0, 0, self.display.pixels.w, self.display.pixels.h));
        if part.is_empty() {
            return Err(Error::NoDisplay);
        }
        let Some(filter) = &self.filter else { return Ok(standin::grab(part)) };
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            let answer = match std::ptr::NonNull::new(image) {
                Some(image) => Ok(Carried(unsafe { CFRetained::retain(image) })),
                None => Err(error_from(error)),
            };
            let _ = tx.send(answer);
        });
        let scale = self.display.scale as f64;
        unsafe {
            let config = SCStreamConfiguration::new();
            // The part to take is given in points from the display's corner, and the size to
            // hand back in pixels: the same rectangle twice, so nothing is scaled.
            config.setSourceRect(CGRect {
                origin: CGPoint { x: part.x as f64 / scale, y: part.y as f64 / scale },
                size: CGSize { width: part.w as f64 / scale, height: part.h as f64 / scale },
            });
            config.setWidth(part.w as usize);
            config.setHeight(part.h as usize);
            config.setShowsCursor(with_cursor);
            config.setCaptureResolution(SCCaptureResolutionType::Best);
            config.setColorSpaceName(kCGColorSpaceSRGB);
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(filter, &config, Some(&done));
        }
        let image = match rx.recv_timeout(PATIENCE) {
            Ok(answer) => answer?.0,
            Err(_) => return Err(Error::Failed("macOS didn't answer in time.".to_string())),
        };
        image_from(&image, part.w as u32, part.h as u32).ok_or_else(|| Error::Failed("macOS handed back a picture that couldn't be read.".to_string()))
    }

    /// Capture part of the display without waiting for it: `done` is told the picture, on one
    /// of ScreenCaptureKit's own threads, when it's ready. For the live magnifier, which asks
    /// on every move of the pointer and mustn't hold the pointer up.
    pub fn grab_later(&self, part: IRect, done: impl Fn(Option<Image>) + Send + 'static) {
        let part = part.intersect(&IRect::new(0, 0, self.display.pixels.w, self.display.pixels.h));
        if part.is_empty() {
            return done(None);
        }
        let Some(filter) = &self.filter else { return done(Some(standin::grab(part))) };
        let (w, h) = (part.w as u32, part.h as u32);
        let answer = RcBlock::new(move |image: *mut CGImage, _error: *mut NSError| {
            done(unsafe { image.as_ref() }.and_then(|image| image_from(image, w, h)));
        });
        let scale = self.display.scale as f64;
        unsafe {
            let config = SCStreamConfiguration::new();
            config.setSourceRect(CGRect {
                origin: CGPoint { x: part.x as f64 / scale, y: part.y as f64 / scale },
                size: CGSize { width: part.w as f64 / scale, height: part.h as f64 / scale },
            });
            config.setWidth(part.w as usize);
            config.setHeight(part.h as usize);
            config.setShowsCursor(false);
            config.setCaptureResolution(SCCaptureResolutionType::Best);
            config.setColorSpaceName(kCGColorSpaceSRGB);
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(filter, &config, Some(&answer));
        }
    }
}

/// Capture part of one display. `part` is in that display's own pixels, from its top-left.
fn grab_part(display: &Display, part: IRect, with_cursor: bool) -> Result<Image, Error> {
    ready(display)?.grab(part, with_cursor)
}

/// One of this app's own windows, as the window server has it, whatever is in front of it: for
/// checking what a window shows without looking at the screen.
pub fn grab_window(window: u32, scale: f32) -> Result<Image, Error> {
    let content = shareable()?;
    let found = unsafe { content.windows() }.iter().find(|w| unsafe { w.windowID() } == window).ok_or(Error::NoDisplay)?;
    let frame = unsafe { found.frame() };
    let (w, h) = ((frame.size.width * scale as f64).round() as usize, (frame.size.height * scale as f64).round() as usize);
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
        let answer = match std::ptr::NonNull::new(image) {
            Some(image) => Ok(Carried(unsafe { CFRetained::retain(image) })),
            None => Err(error_from(error)),
        };
        let _ = tx.send(answer);
    });
    unsafe {
        let filter = SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &found);
        let config = SCStreamConfiguration::new();
        config.setWidth(w);
        config.setHeight(h);
        config.setShowsCursor(false);
        config.setIgnoreShadowsSingleWindow(true);
        config.setColorSpaceName(kCGColorSpaceSRGB);
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&filter, &config, Some(&done));
    }
    let image = match rx.recv_timeout(PATIENCE) {
        Ok(answer) => answer?.0,
        Err(_) => return Err(Error::Failed("macOS didn't answer in time.".to_string())),
    };
    image_from(&image, w as u32, h as u32).ok_or_else(|| Error::Failed("macOS handed back a picture that couldn't be read.".to_string()))
}

/// A context that draws into `data` as this app keeps pixels: BGRA, premultiplied, top-down,
/// sRGB. Its y axis points up, as Core Graphics has it, so row 0 of `data` is the top.
pub fn bitmap_context(data: &mut [u8], w: u32, h: u32) -> Option<CFRetained<CGContext>> {
    if data.len() != w as usize * h as usize * 4 || w == 0 || h == 0 {
        return None;
    }
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // "Premultiplied first" in a little-endian 32-bit word is B, G, R, A in memory.
    const LITTLE_ENDIAN_32: u32 = 2 << 12;
    unsafe { CGBitmapContextCreate(data.as_mut_ptr().cast(), w as usize, h as usize, 8, w as usize * 4, Some(&srgb), CGImageAlphaInfo::PremultipliedFirst.0 | LITTLE_ENDIAN_32) }
}

/// Copy a `CGImage` into an [`Image`] of the given size, converting to sRGB if it isn't.
pub fn image_from(image: &CGImage, w: u32, h: u32) -> Option<Image> {
    let mut out = Image::new(w, h);
    {
        let context = bitmap_context(&mut out.data, w, h)?;
        let whole = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w as f64, height: h as f64 } };
        // Copy, don't blend: the buffer starts as zeros, and nothing should be mixed with them.
        CGContext::set_blend_mode(Some(&context), objc2_core_graphics::CGBlendMode::Copy);
        CGContext::set_interpolation_quality(Some(&context), objc2_core_graphics::CGInterpolationQuality::None);
        CGContext::draw_image(Some(&context), whole, Some(image));
    }
    // The screen is opaque. Whatever alpha came along (rounded window corners at the edge of
    // the desktop, say) would only confuse what's drawn on top.
    for p in out.data.chunks_exact_mut(4) {
        p[3] = 255;
    }
    Some(out)
}

/// Capture `area`, in desktop pixels, into a BGRA image of the same size. Parts that are on no
/// display come out black. Prism's own capture surface and popups are never in it.
pub fn grab(area: IRect, with_cursor: bool) -> Result<Image, Error> {
    if area.is_empty() {
        return Err(Error::NoDisplay);
    }
    if !has_permission() {
        return Err(Error::NoPermission);
    }
    let all = displays();
    let parts: Vec<(&Display, IRect)> = all.iter().map(|d| (d, d.pixels.intersect(&area))).filter(|(_, part)| !part.is_empty()).collect();
    match parts.as_slice() {
        [] => Err(Error::NoDisplay),
        // The usual case, with no copying: the area is all on one display.
        [(display, part)] if *part == area => grab_part(display, part.offset(-display.pixels.x, -display.pixels.y), with_cursor),
        _ => {
            let mut out = Image::new(area.w as u32, area.h as u32);
            out.data.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            for (display, part) in parts {
                let piece = grab_part(display, part.offset(-display.pixels.x, -display.pixels.y), with_cursor)?;
                prism_core::image::copy_rect(&piece.data, piece.w, piece.bounds(), &mut out.data, out.w, part.x - area.x, part.y - area.y);
            }
            Ok(out)
        }
    }
}

/// Capture a whole display.
pub fn grab_display(display: &Display, with_cursor: bool) -> Result<Image, Error> {
    grab(display.pixels, with_cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_display_is_simply_its_pixels() {
        let all = lay_out(&[(1, IRect::new(0, 0, 1512, 982), 2.0)]);
        assert_eq!(all[0].pixels, IRect::new(0, 0, 3024, 1964));
        assert_eq!(all[0].to_pixels(IRect::new(100, 50, 10, 20)), IRect::new(200, 100, 20, 40));
        assert_eq!(all[0].to_points(200, 100), (100.0, 50.0));
        assert_eq!(all[0].to_points(201, 101), (100.5, 50.5), "an odd pixel is half a point");
    }

    #[test]
    fn displays_at_one_scale_make_one_desktop() {
        // A second display to the left of the main one, and one above it.
        let all = lay_out(&[(1, IRect::new(0, 0, 1920, 1080), 1.0), (2, IRect::new(-1920, 0, 1920, 1080), 1.0), (3, IRect::new(0, -1200, 1920, 1200), 1.0)]);
        assert_eq!(all[1].pixels, IRect::new(-1920, 0, 1920, 1080));
        assert_eq!(all[2].pixels, IRect::new(0, -1200, 1920, 1200));
        assert_eq!(display_at(&all, -1, 5).map(|d| d.id), Some(2));
        assert_eq!(display_at(&all, 0, -1).map(|d| d.id), Some(3));
        assert_eq!(display_at(&all, 5000, 0).map(|d| d.id), None);
    }

    #[test]
    fn displays_at_different_scales_never_overlap() {
        // A Retina laptop with a plain monitor to its right, and another to its left.
        let all = lay_out(&[(1, IRect::new(0, 0, 1512, 982), 2.0), (2, IRect::new(1512, 0, 1920, 1080), 1.0), (3, IRect::new(-1920, 0, 1920, 1080), 1.0)]);
        assert_eq!(all[0].pixels, IRect::new(0, 0, 3024, 1964));
        // Its real pixels, placed where the laptop's pixels end.
        assert_eq!(all[1].pixels, IRect::new(3024, 0, 1920, 1080));
        assert_eq!(all[2].pixels, IRect::new(-3840, 0, 1920, 1080));
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert!(a.pixels.intersect(&b.pixels).is_empty(), "{a:?} and {b:?}");
            }
        }
        // A window half on each: every display sees it in its own pixels.
        let window = IRect::new(1412, 100, 200, 100);
        assert_eq!(all[0].to_pixels(window), IRect::new(2824, 200, 400, 200));
        assert_eq!(all[1].to_pixels(window), IRect::new(3024 - 100, 100, 200, 100));
        // The gap after the plain monitor's pixels is on no display.
        assert_eq!(display_at(&all, -3840 + 1920, 0), None);
        assert_eq!(display_of(&all, IRect::new(3000, 0, 100, 100)).map(|d| d.id), Some(2), "most of it is on the monitor");
    }

    #[test]
    fn the_displays_here_are_laid_out() {
        // Whatever this machine has: at least one display, none of them overlapping.
        let all = displays();
        assert!(!all.is_empty());
        assert!(all.iter().all(|d| d.scale >= 1.0 && d.pixels.w >= d.frame.w));
    }
}
