//! Times a built Prism from the outside, the way someone using it would: it presses the shortcut,
//! moves the mouse, and watches the screen. It takes over the desktop for a few minutes, so run
//! it in a test machine.
//!
//! `measure <Prism-…-Portable.exe> [WxH]` times it, on a screen of that size if one is given.
//! `measure look <Prism-…-Portable.exe> <folder> [WxH]` saves pictures of it in use instead.
//! `measure opening <Prism-…-Portable.exe>` only opens, copies and saves, in half a minute: on a
//! busy machine, many short turns of each version tell more than a few long ones.
//! `measure ink <Prism-…-Portable.exe>` only draws, over and over, in a minute, for the same reason.
//! `measure modes` lists the sizes the screen can have.
//!
//! The exe has to be a portable copy in a folder of its own, because its settings are replaced.
//! Nothing here is part of Prism, so one build of this times any version alike.

use prism_core::Image;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, FILETIME, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetProcessTimes;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    match args.first().map(String::as_str) {
        Some("modes") => modes(),
        Some("look") => {
            let _screen = args.get(3).map(|size| Screen::set(size));
            look(Path::new(&args[1]), Path::new(&args[2]));
        }
        Some("opening") => opening(Path::new(&args[1])),
        Some("ink") => ink(Path::new(&args[1])),
        Some(exe) => {
            let _screen = args.get(1).map(|size| Screen::set(size));
            measure(Path::new(exe));
        }
        None => println!("measure <Prism-Portable.exe> [WxH] | look <exe> <folder> [WxH] | opening <exe> | ink <exe> | modes"),
    }
}

// ---------- the screen ----------

fn modes() {
    let mut last = (0, 0);
    let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let mut i = 0;
    while unsafe { EnumDisplaySettingsW(None, ENUM_DISPLAY_SETTINGS_MODE(i), &mut mode) }.as_bool() {
        if last != (mode.dmPelsWidth, mode.dmPelsHeight) {
            last = (mode.dmPelsWidth, mode.dmPelsHeight);
            println!("{}x{} at {} Hz", last.0, last.1, mode.dmDisplayFrequency);
        }
        i += 1;
    }
}

/// Another screen size for as long as this lives. It isn't saved, so Windows goes back to its own.
struct Screen;

impl Screen {
    fn set(size: &str) -> Screen {
        let (w, h) = size.split_once('x').expect("a size such as 3840x2160");
        let mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            dmPelsWidth: w.parse().unwrap(),
            dmPelsHeight: h.parse().unwrap(),
            dmFields: DM_PELSWIDTH | DM_PELSHEIGHT,
            ..Default::default()
        };
        let done = unsafe { ChangeDisplaySettingsW(Some(&mode), CDS_FULLSCREEN) };
        assert_eq!(done, DISP_CHANGE_SUCCESSFUL, "the screen can't be {size}");
        std::thread::sleep(Duration::from_secs(3));
        Screen
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        unsafe {
            ChangeDisplaySettingsW(None, CDS_TYPE(0));
        }
    }
}

fn screen_size() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

fn pixel(x: i32, y: i32) -> (u8, u8, u8) {
    unsafe {
        let dc = GetDC(None);
        let COLORREF(c) = GetPixel(dc, x, y);
        ReleaseDC(None, dc);
        (c as u8, (c >> 8) as u8, (c >> 16) as u8)
    }
}

fn picture() -> Image {
    let (w, h) = screen_size();
    let mut img = Image::new(w as u32, h as u32);
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bmp.into());
        BitBlt(dc, 0, 0, w, h, Some(screen), 0, 0, SRCCOPY | CAPTUREBLT).unwrap();
        SelectObject(dc, old);
        let mut info = header(w, h);
        GetDIBits(dc, bmp, 0, h as u32, Some(img.data.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }
    img
}

fn header(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

static BACKDROP: std::sync::OnceLock<(i32, i32, Vec<u8>)> = std::sync::OnceLock::new();

/// A window over the whole screen with a made-up page on it, so every run captures the same.
fn backdrop() {
    let (w, h) = screen_size();
    let mut px = vec![0u8; (w * h * 4) as usize];
    let mut seed = 0x2545_F491u32;
    for (i, p) in px.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as i32 % w, i as i32 / w);
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let v = if x > w / 2 && x < w - 160 && y > h / 2 && y < h - 160 {
            // A picture: a sky with grain in it.
            [200, (120 + y * 60 / h) as u8 + (seed & 7) as u8, (60 + x * 60 / w) as u8 + (seed & 7) as u8]
        } else if x > 160 && x < w - 160 && y > 160 && y < h - 160 && y % 24 < 11 && (x / 9 + y / 24 * 13) % 7 < 5 && (seed & 3) != 0 {
            [70, 70, 70]
        } else {
            [244, 244, 244]
        };
        p.copy_from_slice(&[v[0], v[1], v[2], 255]);
    }
    let _ = BACKDROP.set((w, h, px));
    std::thread::spawn(move || unsafe {
        unsafe extern "system" fn paint(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            unsafe {
                if msg != WM_PAINT {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                if let Some((w, h, px)) = BACKDROP.get() {
                    SetDIBitsToDevice(dc, 0, 0, *w as u32, *h as u32, 0, 0, 0, *h as u32, px.as_ptr() as *const _, &header(*w, *h), DIB_RGB_COLORS);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
        }
        let class = WNDCLASSW { lpfnWndProc: Some(paint), lpszClassName: w!("MeasureBackdrop"), hCursor: LoadCursorW(None, IDC_ARROW).unwrap(), ..Default::default() };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(WS_EX_TOPMOST, w!("MeasureBackdrop"), w!("Backdrop"), WS_POPUP | WS_VISIBLE, 0, 0, w, h, None, None, None, None).unwrap();
        // On top once, to get past whatever is open, then an ordinary window again.
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(hwnd);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
    std::thread::sleep(Duration::from_millis(800));
}

// ---------- the mouse and keyboard ----------

fn send(input: INPUT) {
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

fn key(vk: u16, up: bool) {
    let flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    send(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: flags, ..Default::default() } } });
}

fn chord(keys: &[u16]) {
    keys.iter().for_each(|k| key(*k, false));
    keys.iter().rev().for_each(|k| key(*k, true));
}

fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) {
    send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, mouseData: data as u32, ..Default::default() } } });
}

fn press() {
    mouse(MOUSEEVENTF_LEFTDOWN, 0);
}

fn release() {
    mouse(MOUSEEVENTF_LEFTUP, 0);
}

fn go(x: i32, y: i32) {
    unsafe {
        let _ = SetCursorPos(x, y);
    }
}

fn rest(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Wait to the microsecond, which `sleep` can't.
fn until(at: Instant) {
    while Instant::now() < at {
        std::hint::spin_loop();
    }
}

/// How long until `done`, in milliseconds. None if it takes more than five seconds.
fn wait(from: Instant, mut done: impl FnMut() -> bool) -> Option<f64> {
    while !done() {
        if from.elapsed() > Duration::from_secs(5) {
            return None;
        }
        std::hint::spin_loop();
    }
    Some(from.elapsed().as_secs_f64() * 1000.0)
}

/// Move along `path`, one step each `every`.
fn trace(path: impl Iterator<Item = (i32, i32)>, every: Duration) -> usize {
    let mut at = Instant::now();
    let mut n = 0;
    for (x, y) in path {
        go(x, y);
        n += 1;
        at += every;
        until(at);
    }
    n
}

// ---------- Prism ----------

struct Prism {
    exe: PathBuf,
    child: std::process::Child,
    saves: PathBuf,
}

const CTRL: u16 = 0x11;
const ALT: u16 = 0x12;
const ENTER: u16 = 0x0D;
const ESC: u16 = 0x1B;

impl Prism {
    fn start(exe: &Path) -> Prism {
        let exe = std::path::absolute(exe).unwrap();
        assert!(exe.file_stem().unwrap().to_string_lossy().contains("Portable"), "this replaces its settings: give it a portable copy");
        let dir = exe.parent().unwrap();
        let saves = dir.join("saves");
        let _ = std::fs::remove_dir_all(&saves);
        std::fs::create_dir_all(&saves).unwrap();
        std::fs::create_dir_all(dir.join("Prism settings")).unwrap();
        let settings = format!(
            r#"{{"onboarded": true, "check_updates": false, "printscreen_prompted": true, "save_dir": {:?}, "start_width": 4.0}}"#,
            saves.to_string_lossy()
        );
        std::fs::write(dir.join("Prism settings").join("settings.json"), settings).unwrap();
        let child = std::process::Command::new(&exe).arg("--background").env("PRISM_LOG", "1").spawn().unwrap();
        Prism { exe, child, saves }
    }

    fn overlay() -> Option<HWND> {
        unsafe { FindWindowW(w!("PrismOverlay"), None).ok().filter(|h| IsWindowVisible(*h).as_bool()) }
    }

    /// Press the shortcut. Milliseconds until the overlay's window is there, and until it can be
    /// seen: the page in the corner of the screen has gone darker.
    fn open(&self) -> (f64, f64) {
        let corner = (100, screen_size().1 - 100);
        let before = pixel(corner.0, corner.1);
        assert!(before.0 > 230, "the page isn't showing: {before:?}");
        let start = Instant::now();
        chord(&[CTRL, ALT, b'S' as u16]);
        let window = wait(start, || Prism::overlay().is_some()).expect("no overlay");
        let seen = wait(start, || pixel(corner.0, corner.1).0 < 225).expect("the overlay doesn't show");
        rest(150);
        (window, seen)
    }

    fn close(&self) {
        chord(&[ESC]);
        wait(Instant::now(), || Prism::overlay().is_none()).expect("the overlay stays");
        rest(150);
    }

    fn handle(&self) -> HANDLE {
        use std::os::windows::io::AsRawHandle;
        HANDLE(self.child.as_raw_handle())
    }

    /// Processor time used so far, in milliseconds.
    fn cpu(&self) -> f64 {
        let mut t = [FILETIME::default(); 4];
        let [made, gone, kernel, user] = &mut t;
        unsafe { GetProcessTimes(self.handle(), made, gone, kernel, user) }.unwrap();
        t[2..].iter().map(|t| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 10_000.0).sum()
    }

    /// Private memory and working set, in megabytes.
    fn memory(&self) -> (f64, f64) {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = std::mem::size_of_val(&m) as u32;
        unsafe { GetProcessMemoryInfo(self.handle(), &mut m as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size) }.unwrap();
        (m.PrivateUsage as f64 / 1048576.0, m.WorkingSetSize as f64 / 1048576.0)
    }

    fn say_memory(&self, when: &str) {
        let (private, working) = self.memory();
        println!("memory, {when}: {private:.1} MB private, {working:.1} MB working set");
    }

    /// Processor time each step of `path` costs, taken 250 times a second.
    fn cost(&self, what: &str, path: impl Iterator<Item = (i32, i32)>) {
        let before = self.cpu();
        let n = trace(path, Duration::from_millis(4));
        rest(100);
        println!("processor time, {what}: {:.2} ms a move ({n} moves)", (self.cpu() - before) / n as f64);
    }

    /// Whole screen, then Enter: milliseconds until the picture can be pasted.
    fn copy(&self) -> f64 {
        let png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        unsafe {
            while OpenClipboard(None).is_err() {
                rest(5);
            }
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
        self.open();
        chord(&[b'F' as u16]);
        rest(150);
        let start = Instant::now();
        chord(&[ENTER]);
        wait(start, || unsafe { IsClipboardFormatAvailable(png) }.is_ok()).expect("nothing was copied")
    }

    /// Whole screen, then Ctrl+S: milliseconds until the file is written.
    fn save(&self) -> f64 {
        use std::os::windows::fs::OpenOptionsExt;
        let files = || std::fs::read_dir(&self.saves).unwrap().flatten().map(|f| f.path()).collect::<Vec<_>>();
        files().iter().for_each(|f| std::fs::remove_file(f).unwrap());
        self.open();
        chord(&[b'F' as u16]);
        rest(150);
        let start = Instant::now();
        chord(&[CTRL, b'S' as u16]);
        wait(start, || {
            // Nobody else has it open any more: it's all there.
            files().first().is_some_and(|f| std::fs::OpenOptions::new().read(true).share_mode(0).open(f).is_ok_and(|f| f.metadata().is_ok_and(|m| m.len() > 0)))
        })
        .expect("nothing was saved")
    }
}

impl Drop for Prism {
    fn drop(&mut self) {
        let _ = std::process::Command::new(&self.exe).arg("--quit").status();
        rest(500);
        let _ = self.child.kill();
    }
}

fn say(what: &str, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    let at = |part: f64| times[((times.len() - 1) as f64 * part).round() as usize];
    println!("{what}: median {:.1} ms, best {:.1}, 19 in 20 under {:.1} ({} times)", at(0.5), at(0.0), at(0.95), times.len());
}

/// To and fro across the page, a wave in each pass, never over the same place twice.
fn scribble(top: i32, step: i32) -> impl Iterator<Item = (i32, i32)> {
    let (w, _) = screen_size();
    let across = (w - 300) / step;
    (0..).map(move |i: i32| {
        let (row, along) = (i / across, i % across);
        let x = if row % 2 == 0 { 150 + along * step } else { 150 + (across - along) * step };
        (x, top + row * 50 + ((i as f32 * 0.35).sin() * 15.0) as i32)
    })
}

fn inked((x, y): (i32, i32)) -> bool {
    let (r, g, b) = pixel(x, y);
    r > 200 && g < 120 && b < 120
}

fn measure(exe: &Path) {
    let (w, h) = screen_size();
    println!("{} on a {w}x{h} screen", exe.display());
    backdrop();
    go(w / 2, h / 2);
    let prism = Prism::start(exe);
    rest(5_000);
    prism.say_memory("idle, 5 s after starting");
    let before = prism.cpu();
    rest(10_000);
    println!("processor time, idle: {:.1} ms in 10 s", prism.cpu() - before);

    let first = prism.open();
    println!("shortcut to overlay, first time: window {:.1} ms, seen {:.1} ms", first.0, first.1);
    prism.say_memory("overlay open, nothing chosen");
    prism.close();
    let (windows, seen): (Vec<_>, Vec<_>) = (0..20).map(|_| (prism.open(), prism.close()).0).unzip();
    say("shortcut to overlay window", windows);
    say("shortcut to overlay seen", seen);

    prism.open();
    prism.cost("moving about with the magnifier", scribble(200, 9).take(400));
    go(60, 60);
    rest(100);
    press();
    prism.cost("dragging out a region", (1..=300).map(|i| (60 + (w - 120) * i / 300, 60 + (h - 120) * i / 300)));
    release();
    rest(300);
    prism.say_memory("region chosen");
    chord(&[b'D' as u16]);
    rest(50);
    let mut path = scribble(150, 9);
    let (x, y) = path.next().unwrap();
    go(x, y);
    press();
    let mut lags = Vec::new();
    for at in path.by_ref().take(300) {
        let start = Instant::now();
        go(at.0, at.1);
        lags.push(wait(start, || inked(at)).expect("the pen doesn't draw"));
        // Not in step with the screen, or every one would wait as long for it.
        rest(3 + lags.len() as u64 % 9);
    }
    say("mouse move to ink on the screen", lags);
    prism.cost("one long pen stroke", path.by_ref().take(700));
    release();
    // Rubbed out and begun again from the top, or a small screen has no room left for it.
    chord(&[CTRL, b'Z' as u16]);
    rest(300);
    let mut path = scribble(150, 9);
    let (x, y) = path.next().unwrap();
    go(x, y);
    press();
    let fast: Vec<_> = path.take(700).collect();
    assert!(!inked(*fast.last().unwrap()), "there's ink there already");
    trace(fast.iter().copied(), Duration::from_millis(1));
    let late = wait(Instant::now(), || inked(*fast.last().unwrap()));
    println!("ink behind the pointer after 700 moves at 1000 a second: {:.1} ms", late.unwrap_or(f64::NAN));
    release();
    rest(300);
    prism.say_memory("one shape drawn");
    chord(&[b'B' as u16]);
    go(w / 4, h / 4);
    press();
    prism.cost("dragging out a blur", (1..=200).map(|i| (w / 4 + w / 3 * i / 200, h / 4 + h / 3 * i / 200)));
    release();
    rest(300);
    prism.close();

    say("Enter to ready to paste", (0..10).map(|_| (prism.copy(), rest(400)).0).collect());
    say("Ctrl+S to file written", (0..10).map(|_| (prism.save(), rest(400)).0).collect());
    for _ in 0..50 {
        prism.copy();
        rest(150);
    }
    rest(5_000);
    prism.say_memory("5 s after 50 more captures");
}

/// The pen alone: how long one move takes to show, and how far behind the ink is when a fast
/// stroke ends. Each stroke is rubbed out, so every one starts on the same page.
fn ink(exe: &Path) {
    let (w, h) = screen_size();
    backdrop();
    go(w / 2, h / 2);
    let prism = Prism::start(exe);
    rest(1_500);
    prism.open();
    go(60, 60);
    rest(100);
    press();
    trace((1..=60).map(|i| (60 + (w - 120) * i / 60, 60 + (h - 120) * i / 60)), Duration::from_millis(4));
    release();
    rest(300);
    chord(&[b'D' as u16]);
    rest(50);
    let start_stroke = || {
        let mut path = scribble(150, 9);
        let (x, y) = path.next().unwrap();
        go(x, y);
        press();
        path
    };
    let rub_out = || {
        release();
        rest(100);
        chord(&[CTRL, b'Z' as u16]);
        rest(200);
    };
    let mut moves = Vec::new();
    for at in start_stroke().take(300) {
        let start = Instant::now();
        go(at.0, at.1);
        moves.push(wait(start, || inked(at)).expect("the pen doesn't draw"));
        rest(3 + moves.len() as u64 % 9);
    }
    rub_out();
    let (mut behind, mut spent) = (Vec::new(), Vec::new());
    for i in 0..30 {
        // Not in step with the screen from one stroke to the next.
        rest(i * 7 % 16);
        let before = prism.cpu();
        let fast: Vec<_> = start_stroke().take(700).collect();
        let last = *fast.last().unwrap();
        assert!(!inked(last), "there's ink there already");
        trace(fast.into_iter(), Duration::from_millis(1));
        behind.push(wait(Instant::now(), || inked(last)).expect("the ink never arrives"));
        spent.push(prism.cpu() - before);
        rub_out();
    }
    say("mouse move to ink on the screen", moves);
    println!("each stroke: {}", behind.iter().map(|t| format!("{t:.1}")).collect::<Vec<_>>().join(" "));
    say("ink behind the pointer after 700 moves at 1000 a second", behind);
    say("processor time for such a stroke", spent);
    prism.close();
}

fn opening(exe: &Path) {
    let (w, h) = screen_size();
    backdrop();
    go(w / 2, h / 2);
    let prism = Prism::start(exe);
    rest(1_500);
    let (windows, seen): (Vec<_>, Vec<_>) = (0..15).map(|_| (prism.open(), prism.close()).0).unzip();
    say("shortcut to overlay window", windows);
    say("shortcut to overlay seen", seen);
    say("Enter to ready to paste", (0..8).map(|_| (prism.copy(), rest(300)).0).collect());
    say("Ctrl+S to file written", (0..8).map(|_| (prism.save(), rest(300)).0).collect());
}

fn look(exe: &Path, out: &Path) {
    std::fs::create_dir_all(out).unwrap();
    let (w, h) = screen_size();
    let shot = |name: &str| std::fs::write(out.join(format!("{name}.png")), prism_core::image::encode_png(&picture()).unwrap()).unwrap();
    backdrop();
    go(w / 3, h / 3);
    let prism = Prism::start(exe);
    rest(2_000);
    prism.open();
    rest(300);
    shot("1-hover");
    let (l, t, r, b) = (w / 4, h / 4, w * 3 / 4, h * 3 / 4);
    go(l, t);
    press();
    trace((1..=30).map(|i| (l + (r - l) * i / 30, t + (b - t) * i / 30)), Duration::from_millis(8));
    rest(100);
    shot("2-dragging");
    release();
    rest(400);
    shot("3-chosen");
    // The toolbar is under the region's right end: along it until a tooltip shows.
    let mut p = POINT::default();
    for (name, back) in [("4-tooltip", 300), ("5-tooltip-hint", 555)] {
        go(r - back, b + 28);
        rest(900);
        shot(name);
    }
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    for (tool, from, to) in [('R', (40, 40), (260, 160)), ('A', (330, 200), (480, 60)), ('E', (520, 40), (700, 160)), ('B', (40, 220), (260, 330)), ('X', (300, 240), (480, 330))] {
        chord(&[tool as u16]);
        go(l + from.0, t + from.1);
        press();
        trace((1..=20).map(|i| (l + from.0 + (to.0 - from.0) * i / 20, t + from.1 + (to.1 - from.1) * i / 20)), Duration::from_millis(8));
        release();
        rest(60);
    }
    chord(&[b'D' as u16]);
    go(l + 40, t + 380);
    press();
    trace((0..220).map(|i| (l + 40 + i * 2, t + 380 + ((i as f32 * 0.09).sin() * 26.0) as i32)), Duration::from_millis(4));
    rest(100);
    shot("6-drawing");
    release();
    rest(100);
    mouse(MOUSEEVENTF_WHEEL, 120);
    mouse(MOUSEEVENTF_WHEEL, 120);
    rest(200);
    shot("7-brush-size");
    chord(&[ENTER]);
    rest(1_200);
    shot("8-popup");
}
