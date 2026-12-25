//! The capture overlay's window: topmost, over the whole virtual desktop.
//!
//! What the overlay shows and does is `prism_overlay`'s, the same on every system. This is the
//! Windows around it: the window and its messages, the DIB its frames are composed into and
//! blitted from, and capturing the screen under it.

use crate::capture::{self, Dib};
use crate::text::GdiText;
use crate::util::{SendHwnd, wide};
use prism_core::{IRect, Image};
use prism_overlay::{Cursor, Host, Key, Mods, Setup, Timer};
pub use prism_overlay::{Finished, Mode, Options, Outcome};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, BeginPaint, BitBlt, EndPaint, GdiFlush, HDC, InvalidateRect, PAINTSTRUCT, RDW_INTERNALPAINT, RedrawWindow,
    SRCCOPY, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetQueueStatus, GetWindowLongPtrW, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND,
    IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, KillTimer, LoadCursorW, PostMessageW, QS_INPUT, RegisterClassExW, SW_HIDE,
    SW_SHOW, SWP_NOMOVE, SWP_NOSIZE, SetCursor, SetCursorPos, SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, ULW_ALPHA, UPDATELAYEREDWINDOWINFO, UpdateLayeredWindowIndirect, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_DPICHANGED,
    WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR};

/// The overlay, in this window.
type Overlay = prism_overlay::Overlay<Window>;

const CLASS: &str = "PrismOverlay";
const CARET_TIMER: usize = 1;
const ANIM_TIMER: usize = 2;
const TIP_TIMER: usize = 3;
const BRUSH_TIMER: usize = 4;
/// Asks for the next animation frame.
const WM_FRAME: u32 = WM_APP + 0x31;
/// Asks for the Save As dialog, once the key press that wanted it has been dealt with.
const WM_SAVE_AS: u32 = WM_APP + 0x32;

/// `SetWindowDisplayAffinity` can leave a window out of screen captures from this build of
/// Windows on: 10 version 2004. Before it the call still succeeds, but blacks the window out in
/// captures instead of leaving it out, so there the overlay is hidden for the moment of capture.
const EXCLUDE_FROM_CAPTURE_SINCE: u32 = 19041;

/// Whether the overlay can be left out of screen captures on a Windows of this build.
fn can_exclude_from_capture(build: u32) -> bool {
    build >= EXCLUDE_FROM_CAPTURE_SINCE
}

/// Whether Windows' "Animation effects" is on.
fn motion_allowed() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

fn key_down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

fn timer_id(timer: Timer) -> usize {
    match timer {
        Timer::Caret => CARET_TIMER,
        Timer::Tip => TIP_TIMER,
        Timer::Brush => BRUSH_TIMER,
    }
}

/// The overlay's window, as the overlay asks things of it. Only handles and plain facts, so
/// that it stays usable from inside the calls Windows makes back into the window procedure.
#[derive(Clone, Copy)]
pub struct Window {
    /// No window at all for an overlay made only for a picture of it, or for a test.
    hwnd: HWND,
    main: SendHwnd,
    /// Where the window is: the whole virtual desktop.
    area: IRect,
    /// Whether the window is kept out of screen captures, so the screen can be captured with it up.
    unseen: bool,
}

impl Host for Window {
    type Text = GdiText;
    type Back = Dib;

    fn shown(&self) -> bool {
        !self.hwnd.is_invalid()
    }

    fn mods(&self) -> Mods {
        Mods { shift: key_down(VK_SHIFT.0), ctrl: key_down(VK_CONTROL.0), alt: key_down(VK_MENU.0) }
    }

    /// Still, for a picture: it's of where everything ends up.
    fn motion(&self) -> bool {
        self.shown() && motion_allowed()
    }

    /// Windows sends one WM_PAINT for any number of these, once input is dealt with. What there
    /// is to show isn't known until then, so it's sent with nothing marked as changed.
    fn request_paint(&self) {
        // With no window there's nothing to paint. And no window is what Windows takes to mean
        // the whole desktop, which must never be asked for.
        if !self.shown() {
            return;
        }
        unsafe {
            let _ = RedrawWindow(Some(self.hwnd), None, None, RDW_INTERNALPAINT);
        }
    }

    /// A layered window gets no WM_PAINT: its frames go out with UpdateLayeredWindow.
    fn present(&self, back: &Dib, dirty: &[IRect]) -> bool {
        // One area is all a layered window can be told of.
        let dirty = dirty.iter().fold(IRect::default(), |all, r| all.union(r));
        let size = SIZE { cx: self.area.w, cy: self.area.h };
        let (src, dst) = (POINT { x: 0, y: 0 }, POINT { x: self.area.x, y: self.area.y });
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let rc = RECT { left: dirty.x, top: dirty.y, right: dirty.right(), bottom: dirty.bottom() };
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &dst,
            psize: &size,
            hdcSrc: back.dc,
            pptSrc: &src,
            crKey: Default::default(),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &rc,
        };
        unsafe {
            let _ = GdiFlush();
            UpdateLayeredWindowIndirect(self.hwnd, &info).as_bool()
        }
    }

    fn start_timer(&self, timer: Timer, ms: u32) {
        if self.shown() {
            unsafe {
                SetTimer(Some(self.hwnd), timer_id(timer), ms, None);
            }
        }
    }

    fn stop_timer(&self, timer: Timer) {
        if self.shown() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), timer_id(timer));
            }
        }
    }

    /// Input waiting goes first: then the frame comes from a timer, which Windows hands out
    /// only once input is dealt with.
    fn request_frame(&self) -> bool {
        if !self.shown() {
            return false;
        }
        unsafe {
            if (GetQueueStatus(QS_INPUT) >> 16) != 0 {
                SetTimer(Some(self.hwnd), ANIM_TIMER, 1, None);
            } else {
                let _ = PostMessageW(Some(self.hwnd), WM_FRAME, WPARAM(0), LPARAM(0));
            }
        }
        true
    }

    fn wait_for_frame(&self) {
        unsafe {
            let _ = DwmFlush();
        }
    }

    fn capture_pointer(&self) {
        if self.shown() {
            unsafe {
                SetCapture(self.hwnd);
            }
        }
    }

    fn release_pointer(&self) {
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    fn move_pointer(&self, x: i32, y: i32) {
        unsafe {
            let _ = SetCursorPos(x, y);
        }
    }

    fn grab_screen(&self, with_pointer: bool) -> Option<Image> {
        if self.unseen {
            return capture::grab(self.area, with_pointer);
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = DwmFlush();
            let grabbed = capture::grab(self.area, with_pointer);
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            grabbed
        }
    }

    fn grab_around(&self, area: IRect) -> Option<Image> {
        capture::grab_quick(area)
    }

    /// The dialog opens from a posted message rather than from inside the key press, so nothing
    /// of the overlay is in use while it's up.
    fn ask_where_to_save(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_SAVE_AS, WPARAM(0), LPARAM(0));
        }
    }

    fn accessible_wanted(&self) -> bool {
        crate::a11y::listening(self.hwnd)
    }

    fn publish_accessible(&self, tree: crate::a11y::Tree) {
        crate::a11y::publish(self.hwnd, tree);
    }
}

impl prism_overlay::Back for Dib {
    fn pixels(&mut self) -> &mut [u8] {
        unsafe {
            // Anything GDI still has to do with the bitmap is done before it's written to.
            let _ = GdiFlush();
            // The bitmap is this size for as long as it lives.
            std::slice::from_raw_parts_mut(self.bits, self.w.max(0) as usize * self.h.max(0) as usize * 4)
        }
    }
}

thread_local! {
    static OPEN: RefCell<Option<SendHwnd>> = const { RefCell::new(None) };
    /// How many calls into the overlay's window procedure are under way, one inside another.
    static CALLS: Cell<u32> = const { Cell::new(0) };
    /// Overlays whose windows have gone, waiting to be freed: see [`Inside`].
    static GONE: RefCell<Vec<*mut Overlay>> = const { RefCell::new(Vec::new()) };
}

/// One call into the overlay's window procedure, from its start to its end.
///
/// Windows calls the procedure from inside itself: closing the window, hiding it or bringing it
/// forward all send it messages there and then, while the call that asked is still using the
/// overlay. So an overlay isn't freed the moment its window goes. It's set aside, and freed
/// when the last call still inside the procedure has returned and nothing can be using it.
struct Inside;

impl Inside {
    fn enter() -> Inside {
        CALLS.set(CALLS.get() + 1);
        Inside
    }

    /// The window of the overlay at `gone` has been destroyed. It's freed once no call is left
    /// inside the procedure, which may be as this one returns.
    fn free_later(gone: *mut Overlay) {
        GONE.with(|waiting| waiting.borrow_mut().push(gone));
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        let left = CALLS.get().saturating_sub(1);
        CALLS.set(left);
        if left == 0 {
            // Taken out first, so that nothing is borrowed while an overlay is being dropped.
            let gone = GONE.with(|waiting| std::mem::take(&mut *waiting.borrow_mut()));
            for overlay in gone {
                // Made by `Box::into_raw` when the window opened, and handed over, once, when
                // the window was destroyed. Guarded like the rest of the procedure: this runs
                // as Windows is being returned to, where a panic would end Prism.
                let _ = crate::crash::guard(|| drop(unsafe { Box::from_raw(overlay) }));
            }
        }
    }
}

/// The overlay window, if one is open.
pub fn current() -> Option<HWND> {
    OPEN.with(|o| o.borrow().map(|h| h.get()))
}

fn register_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let name = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: PCWSTR(name.as_ptr()),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        std::mem::forget(name);
    });
}

/// Capture the screen and open the overlay. Returns false if capture failed.
///
/// With `opts.live`, the screen isn't captured yet: the overlay is a see-through layered window
/// over the running desktop, and the screen is captured the moment a region is chosen.
pub fn open(main: HWND, opts: Options) -> bool {
    if let Some(h) = current() {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
        return true;
    }
    let t0 = std::time::Instant::now();
    let vs = capture::virtual_screen();
    let live = opts.live && opts.preset.is_none();
    // The screen is captured by way of the back buffer, which is about to be drawn over anyway.
    let Some(back) = Dib::new(vs.w, vs.h) else { return false };
    let base = if live {
        None
    } else {
        match capture::grab_through(&back, vs, opts.capture_cursor) {
            Some(b) => Some(b),
            None => return false,
        }
    };
    let t_grab = t0.elapsed();
    register_class();
    let origin = (vs.x, vs.y);
    unsafe {
        let class = wide(CLASS);
        let ex = if live { WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED } else { WS_EX_TOPMOST | WS_EX_TOOLWINDOW };
        let Ok(hwnd) = CreateWindowExW(
            ex,
            PCWSTR(class.as_ptr()),
            PCWSTR(wide(crate::util::APP_NAME).as_ptr()),
            WS_POPUP,
            vs.x,
            vs.y,
            vs.w,
            vs.h,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            return false;
        };
        let disable: BOOL = true.into();
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &disable as *const _ as *const _, 4);
        // Live, the screen is captured with the overlay still up: keep it out of the capture.
        // Windows before 10 version 2004 can't, so there it's hidden for the moment of capture.
        let unseen = live && can_exclude_from_capture(crate::system::windows_build()) && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
        let windows = capture::windows_front_to_back(hwnd, origin).into_iter().map(|w| w.rect).collect();
        let mouse = crate::util::cursor_pos();
        let setup = Setup {
            host: Window { hwnd, main: SendHwnd::new(main), area: vs, unseen },
            text: GdiText::new(),
            back,
            origin,
            size: (vs.w as u32, vs.h as u32),
            base,
            monitors: capture::monitors(origin),
            windows,
            mouse: (mouse.x - origin.0, mouse.y - origin.1),
        };
        // The whole first frame is composed in here, before the window shows, so nothing flashes.
        let ov = Box::new(Overlay::new(setup, opts));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(ov) as isize);
        OPEN.with(|o| *o.borrow_mut() = Some(SendHwnd::new(hwnd)));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        // The frame is ready, so it goes on the screen now, before anything else waiting here.
        let _ = UpdateWindow(hwnd);
        crate::util::force_foreground(hwnd);
        // Opened with a region already chosen, its toolbar fades in from here.
        let _ = PostMessageW(Some(hwnd), WM_FRAME, WPARAM(0), LPARAM(0));
        crate::util::log(&format!("overlay: grab {:?}, visible {:?}, live {live}", t_grab, t0.elapsed()));
    }
    true
}

fn cursor_id(cursor: Cursor) -> PCWSTR {
    match cursor {
        Cursor::Arrow => IDC_ARROW,
        Cursor::Cross => IDC_CROSS,
        Cursor::Hand => IDC_HAND,
        Cursor::Move => IDC_SIZEALL,
        Cursor::Text => IDC_IBEAM,
        Cursor::SizeNS => IDC_SIZENS,
        Cursor::SizeWE => IDC_SIZEWE,
        Cursor::SizeNWSE => IDC_SIZENWSE,
        Cursor::SizeNESW => IDC_SIZENESW,
    }
}

/// Give the pointer the shape the overlay wants for where it is.
fn set_cursor(ov: &Overlay) {
    unsafe {
        SetCursor(LoadCursorW(None, cursor_id(ov.cursor())).ok());
    }
}

/// A virtual-key code as the overlay tells keys apart.
fn key_of(vk: u16) -> Key {
    match vk {
        v if v == VK_ESCAPE.0 => Key::Escape,
        v if v == VK_RETURN.0 => Key::Enter,
        v if v == VK_BACK.0 => Key::Backspace,
        v if v == VK_DELETE.0 => Key::Delete,
        v if v == VK_LEFT.0 => Key::Left,
        v if v == VK_RIGHT.0 => Key::Right,
        v if v == VK_UP.0 => Key::Up,
        v if v == VK_DOWN.0 => Key::Down,
        // A letter key's code is its capital letter.
        v @ 0x41..=0x5A => Key::Letter(v as u8 as char),
        _ => Key::Other,
    }
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Dropped as this returns, by whichever way: an overlay whose window went during this call
    // is freed then, if this is the outermost call.
    let _inside = Inside::enter();
    match crate::crash::guard(|| unsafe { handle_message(hwnd, msg, wp, lp) }) {
        Some(result) => result,
        None => {
            // Something in here panicked. Take the overlay off the screen, so the desktop isn't
            // left covered; the tray app and its shortcuts carry on.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = DestroyWindow(hwnd);
            }
            crate::crash::report("The capture");
            LRESULT(0)
        }
    }
}

/// The capture is over: close first, and do the work after the overlay is gone.
///
/// Hiding the window and destroying it both call back into its window procedure, which takes
/// the overlay for itself, so nothing of the overlay is touched from here on by whoever calls
/// this. The overlay itself is freed only once every call into the procedure has returned (see
/// `Inside`).
unsafe fn close(hwnd: HWND, main: SendHwnd, done: Finished) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        crate::app::overlay_done(main, done);
        let _ = DestroyWindow(hwnd);
    }
}

/// The Save As dialog, with the overlay still open behind it. Nothing of the overlay is borrowed
/// while the dialog is up: it runs its own message loop, which calls back into `wndproc` to
/// paint and tick, and those calls need the overlay for themselves. Cancelling goes back to the
/// capture, as it was; choosing a place finishes it.
unsafe fn save_as(hwnd: HWND) {
    unsafe {
        let overlay = || (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay).as_mut();
        let Some((w, h)) = overlay().and_then(|ov| ov.selection_size()) else { return };
        let (dir, name) = crate::app::save_as_suggestion(w, h);
        let chosen = crate::system::save_dialog(Some(hwnd), &dir, &name);
        // The overlay may have gone while the dialog was up, if Prism was quit: look again.
        let Some(ov) = overlay() else { return };
        if ov.save_as_answer(chosen) {
            // The last thing done with the overlay: this closes its window.
            if let Some(done) = ov.take_finished() {
                close(hwnd, ov.host.main, done);
            }
            return;
        }
        // Coming back to the front sends this window messages of its own, and they're
        // handled then and there with the overlay to themselves. So it's let go of
        // before, and looked up again after: it may even have closed meanwhile.
        crate::util::force_foreground(hwnd);
        if let Some(ov) = overlay() {
            ov.refresh();
        }
    }
}

/// WM_PAINT: bring the back buffer up to date, and blit what changed from it.
unsafe fn paint(ov: &mut Overlay, hwnd: HWND) {
    unsafe {
        for r in ov.paint() {
            let rc = RECT { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() };
            let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
        }
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        // Windows clips this to what changed, and to whatever it wanted painted besides: the
        // back buffer always holds the whole frame.
        let rc = ps.rcPaint;
        if rc.right > rc.left
            && rc.bottom > rc.top
            && let Some(back) = ov.back()
        {
            let _ = BitBlt(dc, rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, Some(back.dc), rc.left, rc.top, SRCCOPY);
        }
        let _ = EndPaint(hwnd, &ps);
    }
    ov.painted();
}

unsafe fn handle_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            OPEN.with(|o| *o.borrow_mut() = None);
            crate::a11y::forget(hwnd);
            // Not freed here: whatever closed the window may still be in the middle of using it.
            Inside::free_later(ptr);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        if msg == WM_SAVE_AS {
            save_as(hwnd);
            return LRESULT(0);
        }
        if msg == WM_GETOBJECT {
            // Answered from what was last published, without touching the overlay.
            return crate::a11y::on_get_object(hwnd, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        let ov = &mut *ptr;
        let result = dispatch(ov, hwnd, msg, wp, lp);
        // Whatever that was may have finished the capture. Closing is the last thing done with
        // the overlay in this call.
        if let Some(done) = ov.take_finished() {
            close(hwnd, ov.host.main, done);
        }
        result
    }
}

/// Hand a message to the overlay.
unsafe fn dispatch(ov: &mut Overlay, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            crate::a11y::WM_A11Y_ACT => {
                match wp.0 as u32 {
                    crate::a11y::ACT_SYNC => ov.publish_accessible(),
                    crate::a11y::ACT_INVOKE => ov.accessible_invoke(lp.0 as i32),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_PAINT => {
                paint(ov, hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                ov.on_mouse_move(x, y);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp);
                ov.on_mouse_down(x, y);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let (x, y) = lparam_xy(lp);
                ov.on_double_click(x, y);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                ov.on_mouse_up(x, y);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                ov.on_right_click();
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                ov.on_wheel((((wp.0 >> 16) & 0xFFFF) as i16) > 0);
                LRESULT(0)
            }
            // Shift and Ctrl turn highlighter snapping off and on mid-stroke: show it straight away.
            WM_KEYDOWN | WM_KEYUP if (wp.0 as u16 == VK_CONTROL.0 || wp.0 as u16 == VK_SHIFT.0) && ov.on_modifier() => LRESULT(0),
            WM_KEYUP if wp.0 as u16 == VK_SHIFT.0 => {
                set_cursor(ov);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if wp.0 as u16 == VK_SHIFT.0 {
                    // Shift changes what a drag in the region does: show it straight away.
                    set_cursor(ov);
                }
                if ov.on_key(key_of(wp.0 as u16)) { LRESULT(0) } else { DefWindowProcW(hwnd, msg, wp, lp) }
            }
            WM_CHAR => {
                if let Some(c) = char::from_u32(wp.0 as u32) {
                    ov.on_char(c);
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                    set_cursor(ov);
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_TIMER if wp.0 == CARET_TIMER => {
                ov.on_timer(Timer::Caret);
                LRESULT(0)
            }
            WM_FRAME => {
                let _ = KillTimer(Some(hwnd), ANIM_TIMER);
                ov.on_frame();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == ANIM_TIMER => {
                let _ = KillTimer(Some(hwnd), ANIM_TIMER);
                ov.on_frame();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIP_TIMER => {
                ov.on_timer(Timer::Tip);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == BRUSH_TIMER => {
                ov.on_timer(Timer::Brush);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // Lost the mouse mid-drag (e.g. a system dialog): drop the drag cleanly.
                if HWND(lp.0 as *mut _) != hwnd {
                    ov.on_pointer_lost();
                }
                LRESULT(0)
            }
            // The overlay spans monitors with different DPIs; never let Windows resize it.
            WM_DPICHANGED => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// An overlay over the picture `base` that no window shows: for pictures of it, and for tests.
fn offscreen(base: Image, origin: (i32, i32)) -> Option<Overlay> {
    let (w, h) = (base.w, base.h);
    let back = Dib::new(w as i32, h as i32)?;
    let setup = Setup {
        host: Window { hwnd: HWND::default(), main: SendHwnd(0), area: IRect::new(origin.0, origin.1, w as i32, h as i32), unseen: false },
        text: GdiText::new(),
        back,
        origin,
        size: (w, h),
        base: Some(base),
        monitors: capture::monitors(origin),
        windows: capture::windows_front_to_back(HWND::default(), origin).into_iter().map(|w| w.rect).collect(),
        mouse: (w as i32 / 3, h as i32 / 3),
    };
    Some(Overlay::offscreen(setup, crate::system::accent(Default::default(), true)))
}

/// The picture the scripted overlay is drawn over: the screen as it is now. With
/// `PRISM_SELFTEST_BASE` naming a file, the screen is kept there the first time and read back
/// from then on, so that two runs draw over the very same picture and can be compared.
fn selftest_base(vs: IRect) -> Option<Image> {
    let Some(path) = std::env::var_os("PRISM_SELFTEST_BASE") else { return capture::grab(vs, false) };
    if let Ok(kept) = std::fs::read(&path)
        && kept.len() >= 8
    {
        let size = |at: usize| u32::from_le_bytes([kept[at], kept[at + 1], kept[at + 2], kept[at + 3]]);
        return Image::from_bgra(size(0), size(4), kept[8..].to_vec()).filter(|img| img.w as i32 == vs.w && img.h as i32 == vs.h);
    }
    let base = capture::grab(vs, false)?;
    let mut kept = Vec::with_capacity(8 + base.data.len());
    kept.extend_from_slice(&base.w.to_le_bytes());
    kept.extend_from_slice(&base.h.to_le_bytes());
    kept.extend_from_slice(&base.data);
    let _ = std::fs::write(&path, kept);
    Some(base)
}

/// Render the overlay offscreen in a scripted state and return the frame. Used by
/// `--selftest-render` to check the look without taking over the screen. The scripts are
/// `prism_overlay`'s (see `Overlay::scene`).
pub fn render_offscreen(script: &str) -> Option<Image> {
    use prism_overlay::Back as _;
    let vs = capture::virtual_screen();
    let base = selftest_base(vs)?;
    let (w, h) = (base.w, base.h);
    let origin = (vs.x, vs.y);
    let mut ov = offscreen(base, origin)?;
    ov.scene(script);
    let composing = std::time::Instant::now();
    ov.compose_all();
    // How long a whole-screen frame takes to draw, for checking paint cost.
    if let Some(path) = std::env::var_os("PRISM_COMPOSE_LOG") {
        let _ = std::fs::write(path, format!("compose {:?}\n", composing.elapsed()));
    }
    let mut data = ov.back_mut()?.pixels().to_vec();
    if ov.is_live() {
        // Check Windows takes the frame, on a layered window that's never shown.
        register_class();
        let class = wide(CLASS);
        if let Ok(hwnd) = unsafe { CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW, PCWSTR(class.as_ptr()), PCWSTR::null(), WS_POPUP, origin.0, origin.1, w as i32, h as i32, None, None, None, None) } {
            ov.host.hwnd = hwnd;
            let affinity = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) }.is_ok();
            eprintln!("layered frame accepted: {}, kept out of captures: {affinity}", ov.present_all());
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        // What DWM would show: the premultiplied frame over the screen.
        for (d, s) in data.chunks_exact_mut(4).zip(ov.screen().data.chunks_exact(4)) {
            let inv = 255 - d[3] as u32;
            for c in 0..3 {
                d[c] = (d[c] as u32 + s[c] as u32 * inv / 255).min(255) as u8;
            }
            d[3] = 255;
        }
    }
    Image::from_bgra(w, h, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An overlay over a blank picture, with nothing on any screen.
    fn overlay() -> Overlay {
        offscreen(Image::new(1600, 900), (-200, 50)).expect("an overlay")
    }

    #[test]
    fn an_overlay_is_freed_only_when_nothing_is_still_inside_it() {
        let waiting = || GONE.with(|gone| gone.borrow().len());
        let outer = Inside::enter();
        let inner = Inside::enter();
        // Its window goes while two calls are under way, as when a key press finishes a capture:
        // the key's call, and inside it the one that destroys the window.
        Inside::free_later(Box::into_raw(Box::new(overlay())));
        drop(inner);
        assert_eq!(waiting(), 1, "the outer call may still be using it");
        drop(outer);
        assert_eq!((waiting(), CALLS.get()), (0, 0));
        // One that goes with only its own call under way is freed as that call returns.
        let only = Inside::enter();
        Inside::free_later(Box::into_raw(Box::new(overlay())));
        assert_eq!(waiting(), 1);
        drop(only);
        assert_eq!(waiting(), 0);
    }

    fn at(x: i32, y: i32) -> LPARAM {
        LPARAM(((y as u16 as isize) << 16) | (x as u16 as isize))
    }

    #[test]
    fn messages_reach_the_overlay_and_a_finished_capture_comes_back() {
        let mut ov = overlay();
        let nowhere = HWND::default();
        let nothing = WPARAM(0);
        unsafe {
            dispatch(&mut ov, nowhere, WM_MOUSEMOVE, nothing, at(700, 300));
            dispatch(&mut ov, nowhere, WM_LBUTTONDOWN, nothing, at(700, 300));
            dispatch(&mut ov, nowhere, WM_MOUSEMOVE, nothing, at(899, 449));
            dispatch(&mut ov, nowhere, WM_LBUTTONUP, nothing, at(899, 449));
        }
        assert_eq!(ov.selection_size(), Some((200, 150)));
        assert!(ov.take_finished().is_none(), "choosing a region doesn't end the capture");

        // Picking a tool by its letter, drawing with it, and Enter.
        unsafe {
            dispatch(&mut ov, nowhere, WM_CHAR, WPARAM('r' as usize), LPARAM(0));
            dispatch(&mut ov, nowhere, WM_LBUTTONDOWN, nothing, at(720, 320));
            dispatch(&mut ov, nowhere, WM_MOUSEMOVE, nothing, at(800, 400));
            dispatch(&mut ov, nowhere, WM_LBUTTONUP, nothing, at(800, 400));
            dispatch(&mut ov, nowhere, WM_KEYDOWN, WPARAM(VK_RETURN.0 as usize), LPARAM(0));
        }
        let done = ov.take_finished().expect("Enter finishes");
        assert_eq!(done.tool, prism_core::Tool::Rect);
        match done.outcome {
            Outcome::Copy(img) => assert_eq!((img.w, img.h), (200, 150)),
            _ => panic!("Enter copies, as it comes"),
        }
    }

    /// Deal with the messages waiting for this thread's windows, for up to `ms` milliseconds
    /// or until the overlay's window has gone.
    fn pump(ms: u64) {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let mut msg = MSG::default();
        while std::time::Instant::now() < until && current().is_some() {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// The real window on the real screen, frozen and then live: opened, a region dragged out,
    /// a rectangle drawn in it, and Enter. Everything is posted to the overlay's own window, so
    /// no key or click goes anywhere else, and nothing is copied or saved: there's no app
    /// behind it to do that. It covers the screen for a moment each time, so it's run by hand:
    ///
    /// `cargo test -p prism-windows the_real_window -- --ignored`
    #[test]
    #[ignore = "covers the screen for a moment; run it by hand"]
    fn the_real_window_opens_takes_a_region_and_closes() {
        for live in [false, true] {
            let opts = Options { live, ..Options::plain(crate::system::accent(Default::default(), true)) };
            assert!(open(HWND::default(), opts), "the overlay opens (live: {live})");
            let hwnd = current().expect("its window");
            pump(150);
            let post = |msg: u32, wp: usize, lp: LPARAM| unsafe {
                let _ = PostMessageW(Some(hwnd), msg, WPARAM(wp), lp);
            };
            let vs = capture::virtual_screen();
            let (x, y) = (vs.w / 2 - 200, vs.h / 2 - 150);
            post(WM_MOUSEMOVE, 0, at(x, y));
            post(WM_LBUTTONDOWN, 0, at(x, y));
            post(WM_MOUSEMOVE, 0, at(x + 200, y + 150));
            post(WM_MOUSEMOVE, 0, at(x + 400, y + 300));
            post(WM_LBUTTONUP, 0, at(x + 400, y + 300));
            pump(200);
            assert!(current().is_some(), "choosing a region leaves it open (live: {live})");
            post(WM_CHAR, 'r' as usize, LPARAM(0));
            post(WM_LBUTTONDOWN, 0, at(x + 50, y + 50));
            post(WM_MOUSEMOVE, 0, at(x + 150, y + 120));
            post(WM_LBUTTONUP, 0, at(x + 150, y + 120));
            pump(200);
            assert!(current().is_some(), "drawing leaves it open (live: {live})");
            post(WM_KEYDOWN, VK_RETURN.0 as usize, LPARAM(0));
            pump(1000);
            assert!(current().is_none(), "Enter finishes and the window goes (live: {live})");
            assert_eq!((GONE.with(|gone| gone.borrow().len()), CALLS.get()), (0, 0), "and the overlay is freed");
        }
    }

    #[test]
    fn keys_are_told_apart_as_the_overlay_knows_them() {
        assert_eq!(key_of(VK_ESCAPE.0), Key::Escape);
        assert_eq!(key_of(VK_RETURN.0), Key::Enter);
        assert_eq!(key_of(b'C' as u16), Key::Letter('C'));
        assert_eq!(key_of(b'Z' as u16), Key::Letter('Z'));
        // A digit types something, but isn't a key the overlay takes on its own.
        assert_eq!(key_of(b'1' as u16), Key::Other);
    }

    #[test]
    fn a_frame_only_blits_what_changed() {
        let mut ov = overlay();
        ov.compose_all();
        assert!(ov.paint().is_empty(), "nothing has happened since");
        ov.on_mouse_move(300, 300);
        ov.paint();
        ov.on_mouse_move(310, 300);
        let changed: i64 = ov.paint().iter().map(|r| r.w as i64 * r.h as i64).sum();
        assert!(changed > 0 && changed < 1600 * 900 / 4, "{changed} pixels for a small move of the pointer");
    }

    /// Pictures of the overlay in use, over a made-up page rather than the screen:
    /// `PRISM_PICTURES=<folder> cargo test -p prism-windows pictures_to_look_at -- --ignored`
    #[test]
    #[ignore = "only draws pictures, for a person to look at"]
    fn pictures_to_look_at() {
        use prism_overlay::Back as _;
        let Some(folder) = std::env::var_os("PRISM_PICTURES").map(std::path::PathBuf::from) else { return };
        for (scale, w, h) in [(1.0, 1600, 900), (1.5, 2400, 1350)] {
            for script in ["hover", "selecting", "chosen", "annotated", "palette", "draw", "text-mode", "toolbar-left", "toolbar-below-center", "keys", "brush", "brush-highlighter"] {
                let mut page = Image::new(w, h);
                for (i, p) in page.data.chunks_exact_mut(4).enumerate() {
                    let (x, y) = ((i as u32 % w) as f32 / scale, (i as u32 / w) as f32 / scale);
                    let card = (x as u32 - x as u32 % 400, y as u32 - y as u32 % 220);
                    let (cx, cy) = (x - card.0 as f32, y - card.1 as f32);
                    let words = cx > 40.0 && cx < 360.0 - (cy as u32 / 22 * 47 % 130) as f32 && (60.0..180.0).contains(&cy) && cy % 22.0 < 9.0 && !(cx as u32 / 6 + cy as u32 / 22 * 5).is_multiple_of(8);
                    let v = if words { 90 } else if (20.0..380.0).contains(&cx) && (30.0..200.0).contains(&cy) { 255 } else { 232 };
                    p.copy_from_slice(&[v, v, v, 255]);
                }
                let at = |n: f32| (n * scale) as i32;
                let whole = IRect::new(0, 0, w as i32, h as i32);
                let setup = Setup {
                    host: Window { hwnd: HWND::default(), main: SendHwnd(0), area: whole, unseen: false },
                    text: GdiText::new(),
                    back: Dib::new(whole.w, whole.h).unwrap(),
                    origin: (0, 0),
                    size: (w, h),
                    base: Some(page),
                    monitors: vec![capture::Monitor { rect: whole, scale }],
                    windows: vec![IRect::new(at(420.0), at(250.0), at(360.0), at(170.0))],
                    mouse: (whole.w / 3, whole.h / 3),
                };
                let mut ov = Overlay::offscreen(setup, prism_core::Rgba::rgb(0x00, 0x78, 0xD4));
                ov.scene(script);
                ov.compose_all();
                let picture = Image::from_bgra(w, h, ov.back_mut().unwrap().pixels().to_vec()).unwrap();
                std::fs::write(folder.join(format!("{script}-{}.png", (scale * 100.0) as i32)), prism_core::image::encode_png(&picture).unwrap()).unwrap();
            }
        }
    }
}
