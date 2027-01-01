//! The settings window: a column of pages on the left, and the chosen page beside it,
//! scrolling under a strip with the window's buttons. Rows are flat and light up under the
//! pointer. Everything is drawn here with tiny-skia, so it's sharp at any scale and
//! can animate. Only the two text boxes are Windows' own, and only while one is being typed in.
//!
//! Changes save as they're made, through `app::update_settings`, which puts each one into
//! effect straight away. Text boxes save a moment after typing stops.
//!
//! Shortcuts are recorded by pressing them. While a shortcut field listens, Prism lets go of its
//! own shortcuts (`app::pause_shortcuts`), so pressing Print Screen there records it rather than
//! starting a capture.
//!
//! Nothing animates, and no timer runs, unless something on screen is moving.

use crate::app::{self, Applied, Saved};
use crate::hotkey::{self, Held};
use crate::text::{GdiText, ui_face};
use crate::ui::{self, Btn, IconExtra};
use crate::util::wide;
use prism_core::doc::{Tool, ToolKeys, WIDTHS};
use prism_core::icon::{render_dragged, rounded_rect};
use prism_core::render::{blend_mask, paint_color};
use prism_core::settings::{EnterAction, FinishKey, Hotkeys, Loaded, PopupPosition, QuickFinish, Settings, Smoothing, ToolbarPlace, WindowsKey};
use prism_core::{IRect, Rgba, naming};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;
use tiny_skia::{FillRule, LineCap, Paint, PathBuilder, PixmapMut, PixmapPaint, Stroke, Transform};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, ClientToScreen, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, FF_DONTCARE, GdiFlush,
    GetMonitorInfoW, GetSysColor, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, OUT_TT_PRECIS, PAINTSTRUCT, SRCCOPY, ScreenToClient, SelectObject, SetBkColor, SetTextColor, SYS_COLOR_INDEX,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{EM_CHARFROMPOS, EM_REPLACESEL, EM_SETCUEBANNER, EM_SETMARGINS, EM_SETSEL, MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_SNAPSHOT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

pub const PAGE_GENERAL: usize = 0;
const TABS: [&str; 4] = ["General", "Shortcuts", "Capturing", "Saving"];
/// The tabs' names on the command line, for the developer preview.
const TAB_KEYS: [&str; 4] = ["general", "shortcuts", "capturing", "saving"];

// Sizes, in pixels at 100%.
const WIDTH: f32 = 920.0;
const HEIGHT: f32 = 680.0;
/// The strip along the top of the page, over which it scrolls: the window's drag area, with
/// minimize and close.
const STRIP_H: f32 = 40.0;
/// The column of pages on the left.
const NAV_W: f32 = 184.0;
const NAV_ITEM_H: f32 = 32.0;
const NAV_INSET: f32 = 10.0;
/// Space either side of the page's text.
const MARGIN: f32 = 44.0;
const CAPTION_W: f32 = 46.0;
const CAPTION_H: f32 = 34.0;
const SEG_INSET: f32 = 2.0;
/// How far a row's hover reaches past its text either side.
const ROW_PAD: f32 = 10.0;
const SECTION_GAP: f32 = 34.0;
const CONTROL_H: f32 = 30.0;
/// The corners of buttons, fields and choices.
const RADIUS: f32 = 6.0;
/// How far a page rises as it comes in.
const PAGE_RISE: f32 = 4.0;
const TOOL_COLUMNS: i32 = 3;

const ANIM_TIMER: usize = 1;
const TEXT_TIMER: usize = 2;
const SAVED_TIMER: usize = 3;
const BAR_TIMER: usize = 4;
const FRAME_MS: u32 = 15;
/// How fast a scroll glides to where it's headed: about 70 ms to cover two thirds of the way.
const SCROLL_RATE: f32 = 14.0;
const TEXT_SAVE_DELAY_MS: u32 = 500;
const SAVED_MS: u32 = 1800;
const BAR_IDLE_MS: u32 = 900;

const SHORTCUTS: [(&str, &str); 5] = [
    ("Capture a region", "Drag to select, or click a window."),
    ("Capture the screen", "The whole screen under the pointer, straight away."),
    ("Copy text from the screen", "Select a region and the text in it is copied."),
    ("Capture the last region again", "The same part of the screen as last time, copied or saved straight away."),
    ("Mark up the last region again", "The same part of the screen as last time, chosen and ready to draw on."),
];
/// The region shortcut as the welcome offers it.
const OWN_SHORTCUT: (&str, &str) = ("A shortcut of your own", "Click to change it. It works alongside the others.");
const RECORDING_NOTE: &str = "Press the keys you want, or Esc to leave it as it was.";
const SHORTCUTS_NOTE: &str = "Click a shortcut and press new keys. While it listens, Backspace puts back the default and Delete turns it off.";
const TOOLS_NOTE: &str = "Click a letter, then press another. Giving a tool a letter another tool has swaps them. C, F and O are kept for the colour picker, the whole screen and copying text.";
const TOOL_LISTENING: &str = "Press a letter for this tool. Esc cancels and Backspace puts back its default.";
/// What each of Snipping Tool's keys says as it's switched off, and on.
const WIN_SHIFT_S_OFF: &str = "Windows' own capture shortcut. It opens Snipping Tool now.";
/// The same, where Windows has been told to leave the Win+S shortcuts alone.
const WIN_SHIFT_S_DEAD: &str = "Windows' own capture shortcut. It's turned off in Windows now.";
const PRINT_SCREEN_OFF: &str = "Print Screen on its own. It opens Snipping Tool now.";
/// The same, where Windows has been told not to give it to Snipping Tool, or never did.
const PRINT_SCREEN_COPIES: &str = "Print Screen on its own. It copies the whole screen now.";
const KEY_ON: &str = "Captures a region or a window, instead of Snipping Tool.";
const KEY_WAITING: &str = "Works now. For apps run as administrator, sign out and back in once.";
const KEY_FAILED: &str = "Windows wouldn't let Prism have this key. Try turning it off and on again.";
const KEY_NOT_NOTED: &str = "Windows' own setting was left alone: Prism couldn't save a note of how it was, to put it back later. Once its settings file can be written, turn this off and on again.";
const KEY_UNREAD: &str = "Windows' own setting was left alone: Windows wouldn't let Prism read how it's set, so there was nothing to note for putting it back later. Try turning this off and on again.";
const KEY_OWED: &str = "Windows wouldn't let its own setting be put back, so this may not open Snipping Tool yet. Prism tries again each time it starts.";
const SEARCH_ON: &str = "Windows turns Win+S off along with Win+Shift+S, so Prism opens Search for it.";
const SEARCH_OFF: &str = "Win+S does nothing. Search still opens from the taskbar, or with Win+Q.";
const QUICK: [(&str, QuickFinish); 5] =
    [("Off", QuickFinish::Off), ("Shift", QuickFinish::Shift), ("Ctrl", QuickFinish::Ctrl), ("Alt", QuickFinish::Alt), ("Always", QuickFinish::Always)];
const FINISH_KEYS: [(&str, FinishKey); 3] = [("Enter", FinishKey::Enter), ("Esc", FinishKey::Escape), ("Both", FinishKey::Both)];
const ENTER: [(&str, EnterAction); 3] = [("Copy", EnterAction::Copy), ("Save", EnterAction::Save), ("Both", EnterAction::CopyAndSave)];
const SMOOTHING: [(&str, Smoothing); 4] = [("Off", Smoothing::Off), ("Light", Smoothing::Light), ("Medium", Smoothing::Medium), ("Strong", Smoothing::Strong)];
/// The toolbar picker's spots, in the order `bar_spots` lays them out.
const TOOLBAR_PLACES: [(&str, ToolbarPlace); 8] = [
    ("Above the region, at its left end.", ToolbarPlace::AboveLeft),
    ("Above the region, in the middle.", ToolbarPlace::AboveCenter),
    ("Above the region, at its right end.", ToolbarPlace::AboveRight),
    ("Standing up along the region's left side.", ToolbarPlace::Left),
    ("Standing up along the region's right side.", ToolbarPlace::Right),
    ("Below the region, at its left end.", ToolbarPlace::BelowLeft),
    ("Below the region, in the middle.", ToolbarPlace::BelowCenter),
    ("Below the region, at its right end.", ToolbarPlace::BelowRight),
];

const POPUP_POSITIONS: [(&str, PopupPosition); 6] = [
    ("Top left", PopupPosition::TopLeft),
    ("Top centre", PopupPosition::TopCenter),
    ("Top right", PopupPosition::TopRight),
    ("Bottom left", PopupPosition::BottomLeft),
    ("Bottom centre", PopupPosition::BottomCenter),
    ("Bottom right", PopupPosition::BottomRight),
];
const CHIPS: [(&str, &str); 3] = [("Date", "{date}"), ("Time", "{time}"), ("Size", "{w}x{h}")];

fn shortcut(keys: &Hotkeys, slot: usize) -> &str {
    match slot {
        0 => &keys.region,
        1 => &keys.screen,
        2 => &keys.text,
        3 => &keys.last,
        _ => &keys.last_markup,
    }
}

fn set_shortcut(keys: &mut Hotkeys, slot: usize, text: &str) {
    let field = match slot {
        0 => &mut keys.region,
        1 => &mut keys.screen,
        2 => &mut keys.text,
        3 => &mut keys.last,
        _ => &mut keys.last_markup,
    };
    *field = text.to_string();
}

fn default_shortcut(slot: usize) -> String {
    shortcut(&Hotkeys::default(), slot).to_string()
}

/// Whether a shortcut is as it comes.
fn is_default(s: &State, slot: usize) -> bool {
    hotkey::same(shortcut(&s.settings.hotkeys, slot), &default_shortcut(slot))
}

/// The colours a capture can start with, after "Last": the eight on the toolbar, and the chosen
/// one if it isn't among them.
fn color_choices(settings: &Settings) -> Vec<Rgba> {
    let mut colors: Vec<Rgba> = settings.palette.iter().take(8).copied().collect();
    if let Some(c) = settings.start_color.filter(|c| !colors.contains(c)) {
        colors.push(c);
    }
    colors
}

/// The sizes a capture can start with, after "Last": the toolbar's steps, and the chosen one if
/// it isn't among them.
fn width_choices(settings: &Settings) -> Vec<f32> {
    let mut widths = WIDTHS.to_vec();
    if let Some(w) = settings.start_width.filter(|w| !widths.iter().any(|x| (x - w).abs() < 0.01)) {
        widths.push(w);
        widths.sort_by(f32::total_cmp);
    }
    widths
}

fn color_name(c: Rgba) -> String {
    const NAMES: [&str; 8] = ["red", "orange", "yellow", "green", "blue", "purple", "black", "white"];
    match Rgba::DEFAULT_PALETTE.iter().position(|x| *x == c) {
        Some(i) => NAMES[i].to_string(),
        None => c.to_hex(),
    }
}

/// The tool a "Pick up a tool" choice means: the first choice, Select, is "none".
fn auto_tool_of(choice: usize) -> Option<Tool> {
    Tool::ALL.get(choice).copied().filter(|t| *t != Tool::Select)
}

fn auto_tool_choice(tool: Option<Tool>) -> usize {
    tool.and_then(|t| Tool::ALL.iter().position(|x| *x == t)).unwrap_or(0)
}

// --- Colours ----------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Palette {
    dark: bool,
    /// Windows' high contrast: lines are drawn solid, in its own colours.
    high_contrast: bool,
    bg: Rgba,
    /// The column of pages: a step darker than the page on dark, a touch greyer on light.
    rail: Rgba,
    /// What see-through fills and lines are made of: white on dark, black on light.
    ink: Rgba,
    text: Rgba,
    secondary: Rgba,
    subtle: Rgba,
    muted: Rgba,
    accent: Rgba,
    on_accent: Rgba,
    warning: Rgba,
}

const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    Rgba { r, g, b, a: 255 }
}

/// Graphite rather than black, in pure greys, with Prism's violet, from its icon, a step lighter on dark so it
/// reads. `with_accent` swaps in the accent the settings ask for.
const DARK: Palette = Palette {
    dark: true,
    high_contrast: false,
    bg: rgb(0x1C, 0x1C, 0x1C),
    rail: rgb(0x17, 0x17, 0x17),
    ink: rgb(0xFF, 0xFF, 0xFF),
    text: rgb(0xF5, 0xF5, 0xF5),
    secondary: rgb(0xCE, 0xCE, 0xCE),
    subtle: rgb(0xA2, 0xA2, 0xA2),
    muted: rgb(0x78, 0x78, 0x78),
    accent: rgb(0x8B, 0x5C, 0xF6),
    on_accent: rgb(0xFF, 0xFF, 0xFF),
    warning: rgb(0xF5, 0xA5, 0x24),
};

const LIGHT: Palette = Palette {
    dark: false,
    high_contrast: false,
    bg: rgb(0xFF, 0xFF, 0xFF),
    rail: rgb(0xF7, 0xF7, 0xF7),
    ink: rgb(0x00, 0x00, 0x00),
    text: rgb(0x18, 0x18, 0x18),
    secondary: rgb(0x40, 0x40, 0x40),
    subtle: rgb(0x5F, 0x5F, 0x5F),
    muted: rgb(0x8B, 0x8B, 0x8B),
    accent: rgb(0x7C, 0x3A, 0xED),
    on_accent: rgb(0xFF, 0xFF, 0xFF),
    warning: rgb(0xB4, 0x53, 0x09),
};

impl Palette {
    fn current() -> Palette {
        if is_high_contrast() {
            let c = |index: i32| {
                let v = unsafe { GetSysColor(SYS_COLOR_INDEX(index)) };
                rgb(v as u8, (v >> 8) as u8, (v >> 16) as u8)
            };
            // Window, window text, grey text, highlight, highlight text.
            let (bg, text, grey, hi, hi_text) = (c(5), c(8), c(17), c(13), c(14));
            return Palette {
                dark: luminance(bg) < 0.5,
                high_contrast: true,
                bg,
                rail: bg,
                ink: text,
                text,
                secondary: text,
                subtle: text,
                muted: grey,
                accent: hi,
                on_accent: hi_text,
                warning: text,
            };
        }
        if system_uses_dark_apps() { DARK } else { LIGHT }
    }

    /// The palette with the accent the settings ask for. High contrast keeps Windows' own.
    fn with_accent(mut self, choice: prism_core::settings::Accent) -> Palette {
        if !self.high_contrast {
            self.accent = crate::system::accent(choice, self.dark);
            self.on_accent = crate::system::on_accent(self.accent);
        }
        self
    }

    /// The ink at an opacity: the stuff glass and quiet fills are made of.
    fn ink(&self, opacity: f32) -> Rgba {
        alpha(self.ink, opacity)
    }

    /// A line: see-through normally, solid in high contrast so it shows.
    fn line(&self, opacity: f32) -> Rgba {
        if self.high_contrast { self.text } else { self.ink(opacity) }
    }

    fn tone(&self, tone: Tone) -> Rgba {
        match tone {
            Tone::Text => self.text,
            Tone::Subtle => self.subtle,
            Tone::Muted => self.muted,
            Tone::Accent => self.accent,
            Tone::Warning => self.warning,
        }
    }
}

fn alpha(c: Rgba, opacity: f32) -> Rgba {
    Rgba { a: (c.a as f32 * opacity.clamp(0.0, 1.0)).round() as u8, ..c }
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgba { r: ch(a.r, b.r), g: ch(a.g, b.g), b: ch(a.b, b.b), a: ch(a.a, b.a) }
}

/// `top` laid over an opaque `base`.
fn over(base: Rgba, top: Rgba) -> Rgba {
    let t = top.a as f32 / 255.0;
    Rgba { a: 255, ..mix(base, Rgba { a: 255, ..top }, t) }
}

fn luminance(c: Rgba) -> f32 {
    (0.2126 * c.r as f32 + 0.7152 * c.g as f32 + 0.0722 * c.b as f32) / 255.0
}

fn colorref(c: Rgba) -> COLORREF {
    COLORREF(c.r as u32 | (c.g as u32) << 8 | (c.b as u32) << 16)
}

fn is_high_contrast() -> bool {
    let mut info = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, Some(&mut info as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
            && info.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}

fn system_uses_dark_apps() -> bool {
    let mut value = 1u32;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    status.is_ok() && value == 0
}

/// Whether Windows' "Animation effects" is on.
fn motion_allowed() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

// --- Animation --------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    /// A row or control lit under the pointer.
    Hover(Ctl),
    /// One choice of several lit under the pointer.
    HoverPart(Ctl, usize),
    /// A switch's knob, or the pill of a set of choices, at its place.
    Slide(Ctl),
    Pressed(Ctl),
    Divider,
    Saved,
    Bar,
    /// The welcome's page sliding in.
    Page,
}

/// How a value heads for its target. Both slow down as they arrive and settle without passing
/// it, and both can be sent somewhere new halfway.
#[derive(Clone, Copy)]
enum Motion {
    /// For opacity and colour: closes a share of the gap every instant (an exponential
    /// ease-out). `up` and `down` are time constants in seconds, rising and falling: the value
    /// is about 95% there after three of them. Hover lights quickly and lets go a little slower.
    Ease { up: f32, down: f32 },
    /// For things that move: a critically damped spring at `omega` radians a second. It keeps
    /// its speed when sent somewhere new, never passes its target, and from rest eases in over
    /// the first frames rather than jumping, as a hand-moved thing would.
    Glide { omega: f32 },
}

struct Anim {
    value: f32,
    velocity: f32,
    target: f32,
    motion: Motion,
}

/// Rows and buttons under the pointer: about 75 ms on, 150 ms off.
const HOVER: Motion = Motion::Ease { up: 0.025, down: 0.05 };
const QUICK_FADE: Motion = HOVER;
/// Pressing: on almost at once, off a little after.
const PRESS: Motion = Motion::Ease { up: 0.015, down: 0.04 };
/// The header's line, the scroll bar and "Saved": about 120 ms on, 270 ms off.
const SLOW_FADE: Motion = Motion::Ease { up: 0.04, down: 0.09 };
/// A switch's knob, the chosen part of a set of choices and the page in the rail: about 150 ms.
const GLIDE: Motion = Motion::Glide { omega: 40.0 };
/// "Saved": there at once, so it's never late, then gone over about 180 ms.
const SAVED_FADE: Motion = Motion::Ease { up: 0.001, down: 0.06 };
/// A page coming in: about 160 ms.
const PAGE_IN: Motion = Motion::Ease { up: 0.05, down: 0.05 };

#[derive(Default)]
struct Anims {
    map: HashMap<Key, Anim>,
    last: Option<Instant>,
    /// Windows' animation effects are off: everything jumps.
    still: bool,
}

impl Anims {
    /// The value for `key` as it heads for `target`. New keys start there, so nothing animates
    /// the first time it's drawn.
    fn follow(&mut self, key: Key, target: f32, motion: Motion) -> f32 {
        let still = self.still;
        let anim = self.map.entry(key).or_insert(Anim { value: target, velocity: 0.0, target, motion });
        anim.target = target;
        anim.motion = motion;
        if still {
            anim.value = target;
            anim.velocity = 0.0;
        }
        anim.value
    }

    fn value(&self, key: Key) -> f32 {
        self.map.get(&key).map(|a| a.value).unwrap_or(0.0)
    }

    /// Move everything on by the time since the last frame. True while anything still moves.
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        // The first frame after a rest moves as one at 120 Hz would, rather than not at all.
        let dt = self.last.map_or(1.0 / 120.0, |t| (now - t).as_secs_f32()).clamp(0.0, 0.05);
        self.last = Some(now);
        let mut moving = false;
        for anim in self.map.values_mut() {
            let gap = anim.target - anim.value;
            if gap.abs() < 0.002 && anim.velocity.abs() < 0.02 {
                anim.value = anim.target;
                anim.velocity = 0.0;
                continue;
            }
            match anim.motion {
                Motion::Ease { up, down } => {
                    let tau = if gap > 0.0 { up } else { down };
                    anim.value += gap * (1.0 - (-dt / tau).exp());
                    anim.velocity = 0.0;
                }
                Motion::Glide { omega } => {
                    // The exact step of x'' = -ω²x - 2ωx', with x the distance still to go, so
                    // a long frame lands where a run of short ones would.
                    // Moving toward the target faster than ω times the distance left would carry it
                    // past and back, as when a glide is sent somewhere nearer mid-flight. Capping
                    // that speed keeps every path one-way.
                    let x = -gap;
                    let v = if anim.velocity * x < 0.0 && anim.velocity.abs() > omega * x.abs() { -omega * x } else { anim.velocity };
                    let decay = (-omega * dt).exp();
                    let k = v + omega * x;
                    anim.value = anim.target + (x + k * dt) * decay;
                    anim.velocity = (v - omega * k * dt) * decay;
                }
            }
            // Close enough: land exactly, so the last frame drawn is the resting one.
            if (anim.target - anim.value).abs() < 0.002 && anim.velocity.abs() < 0.02 {
                anim.value = anim.target;
                anim.velocity = 0.0;
            }
            moving = true;
        }
        moving
    }

    /// Whether anything is still on its way: drawing sets new targets after `tick`.
    fn busy(&self) -> bool {
        self.map.values().any(|a| (a.target - a.value).abs() >= 0.002 || a.velocity.abs() >= 0.02)
    }

    fn settle(&mut self) {
        self.last = None;
    }
}

// --- What's on the page -----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Ctl {
    Tab,
    Minimize,
    Close,
    /// The welcome's buttons at the foot.
    Back,
    Next,
    Autostart,
    Accent,
    CheckUpdates,
    /// Check for, install or fetch a new version, as the update has got to.
    Update,
    /// Whether Prism has one of Snipping Tool's keys.
    TakeKey(WindowsKey),
    /// Whether Win+S opens Windows Search while Prism has Win+Shift+S.
    WinSearch,
    Recorder(usize),
    ToolKey(usize),
    ResetToolKeys,
    LiveCapture,
    Magnifier,
    Cursor,
    QuickFinish,
    AutoTool,
    StartColor,
    StartWidth,
    Smoothing,
    FinishKey,
    EnterAction,
    SaveCopies,
    Notify,
    PopupPosition,
    ToolbarPlace,
    Folder,
    Browse,
    OpenFolder,
    FileName,
    Chip(usize),
    /// Which app to bring settings over from.
    ImportFrom,
    /// Bring the chosen app's settings over, or put back what was there.
    Import,
    /// Open the form on GitHub that reports a problem.
    Report,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Folder,
    FileName,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tone {
    Text,
    Subtle,
    Muted,
    Accent,
    Warning,
}

#[derive(Clone)]
enum Seg {
    Text(&'static str),
    Icon(Tool),
    /// A colour, as a dot of it.
    Swatch(Rgba),
    /// A size, as a dot that big.
    Dot(f32),
}

#[derive(Clone)]
enum Kind {
    Toggle(bool),
    Segments { segs: Vec<Seg>, selected: usize, seg_w: i32 },
    Button { label: &'static str, ghost: bool },
    /// The one button that moves things on, in the accent colour.
    Primary { label: &'static str },
    Recorder(usize),
    ToolKey(usize),
    Field(Field),
    Picker(usize),
    /// Where the editing toolbar goes around the region; the spot chosen.
    BarPicker(usize),
    /// A list to choose from, showing the item chosen.
    Dropdown { label: &'static str },
}

#[derive(Clone)]
struct Control {
    ctl: Ctl,
    /// In page coordinates: before scrolling, from the top of the scrolling area.
    rect: IRect,
    kind: Kind,
}

struct Row {
    rect: IRect,
    label: String,
    label_x: i32,
    desc: Vec<String>,
    tone: Tone,
    /// What the row lights for and, for a switch, what a click anywhere on it toggles.
    ctl: Option<Ctl>,
    toggles: bool,
    icon: Option<Tool>,
    /// Key caps drawn before the control, ending at `caps_right` and centred `caps_dy` below the
    /// row's top: groups such as "Win+Shift+S",
    /// with "or" between them. Faint while `caps_on` is false.
    caps: Vec<String>,
    caps_right: i32,
    caps_dy: i32,
    caps_on: bool,
    /// Keys drawn large where the label would be: the welcome's answers to which keys open Prism.
    /// The label still names the row for a screen reader.
    lead: Option<String>,
}

struct Note {
    x: i32,
    y: i32,
    lines: Vec<String>,
    tone: Tone,
    font: Font,
}

struct Heading {
    text: &'static str,
    x: i32,
    y: i32,
}

#[derive(Default)]
struct Scene {
    height: i32,
    headings: Vec<Heading>,
    rows: Vec<Row>,
    controls: Vec<Control>,
    notes: Vec<Note>,
    /// A shortcut drawn large across the page, from this height, with others that do the same
    /// small under it: the welcome shows the capture keys.
    big_caps: Option<(String, Vec<String>, i32)>,
}

// --- State ------------------------------------------------------------------------------------

struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Option<Canvas> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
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
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bitmap.into());
            Some(Canvas { dc, bitmap, old, bits: bits as *mut u8, w, h })
        }
    }

    fn pixmap(&mut self) -> PixmapMut<'_> {
        let slice = unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize) };
        PixmapMut::from_bytes(slice, self.w as u32, self.h as u32).expect("canvas")
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct State {
    hwnd: HWND,
    scale: f32,
    palette: Palette,
    font: GdiText,
    canvas: Option<Canvas>,
    settings: Settings,
    /// Read from the registry once, as it isn't part of the settings file.
    autostart: bool,
    /// Snipping Tool's keys that were switched on here and couldn't be taken, and why.
    key_trouble: Vec<(WindowsKey, app::Takeover)>,
    scene: Scene,
    scene_stale: bool,
    anims: Anims,
    scroll: f32,
    scroll_to: f32,
    /// When the scroll last moved, so it glides by the time that passed, however late a frame.
    scroll_frame: Option<Instant>,
    /// The page shown, of `TABS`.
    page: usize,
    /// How far each page was scrolled, so going back to one finds it where it was left.
    page_scroll: [f32; 4],
    hover: Option<(Ctl, usize)>,
    hover_row: Option<Ctl>,
    pressed: Option<(Ctl, usize)>,
    /// Which of its two the update button was (see [`button_part`]) in the last picture drawn
    /// of the window, or [`UNSEEN`] if it wasn't in view there. A click or a key press is of
    /// what's on the screen, and the page as laid out can be ahead of that: what a screen
    /// reader asks lays it out afresh without drawing it.
    update_drawn: usize,
    thumb_grab: Option<i32>,
    near_bar: bool,
    tracking_leave: bool,
    focus: Option<Ctl>,
    /// The focus was moved with the keyboard, so it gets a ring.
    focus_ring: bool,
    recording: Option<usize>,
    /// Modifiers held while listening, as "Ctrl+Alt".
    held: String,
    /// The keys that just finished a recording are still down: their typing and release are ignored.
    swallow_keys: bool,
    slot_notes: [Option<String>; 5],
    /// Why Print Screen couldn't be registered, when it's switched on.
    print_screen_problem: Option<String>,
    tool_listening: Option<usize>,
    tool_note: Option<String>,
    saved: Option<(String, bool)>,
    /// The "Saved" pill is showing; its text stays while it fades out.
    saved_on: bool,
    editing: Option<Field>,
    edit: HWND,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    preview: bool,
    /// This window is the welcome rather than Settings.
    welcome: Option<Welcome>,
    /// Other screenshot apps found on this computer, with settings that can come over.
    imports: Vec<crate::import::Other>,
    /// The last app brought over, and the settings from before, so Undo can put them back.
    /// Which of `imports` the dropdown has chosen.
    import_pick: usize,
    import_undo: Option<(usize, Settings)>,
    /// The canvas's size, kept for while it's lent out to be drawn on.
    canvas_size: (i32, i32),
}

/// Where the welcome is up to.
struct Welcome {
    page: usize,
    /// Which way the last page change went, so the new page slides in from that side.
    forward: bool,
    opened: Instant,
    /// Close by starting a capture, from the last page's button.
    capture_after: bool,
}

thread_local! {
    static CURRENT: Cell<Option<HWND>> = const { Cell::new(None) };
    static CURRENT_WELCOME: Cell<Option<HWND>> = const { Cell::new(None) };
}

/// A window's state, as the window holds it. Windows calls the window procedure again while it's
/// already in the middle of a message: when a handler destroys the window, moves the focus,
/// opens a menu or a folder dialog. So the state is shared and counted, and borrowed one user at
/// a time. Whoever is working on it keeps it alive even if the window goes meanwhile, and a call
/// that arrives while it's in use is turned away (see [`with_state`]) instead of being handed a
/// second `&mut` to the same thing.
type Shared = Rc<RefCell<State>>;

/// The state of the window `hwnd`, if it has one, held for as long as the caller keeps it.
fn shared(hwnd: HWND) -> Option<Shared> {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<State>;
    if raw.is_null() {
        return None;
    }
    // The pointer is the window's own count, made by `Rc::into_raw` in `build` and given up in
    // WM_DESTROY, which clears it first. Both happen on this thread, so it's live here.
    unsafe {
        Rc::increment_strong_count(raw);
        Some(Rc::from_raw(raw))
    }
}

/// Run `work` on the window's state. `None` if the window has none, or if it's in use further
/// up the stack, in which case nothing is done.
fn with_state<R>(hwnd: HWND, work: impl FnOnce(&mut State) -> R) -> Option<R> {
    let shared = shared(hwnd)?;
    let mut state = shared.try_borrow_mut().ok()?;
    Some(work(&mut state))
}

impl Drop for State {
    fn drop(&mut self) {
        // Closing while listening still gives Prism its shortcuts back.
        if self.recording.is_some() && !self.preview {
            app::pause_shortcuts(false);
        }
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.edit_font.0));
            let _ = DeleteObject(HGDIOBJ(self.edit_brush.0));
        }
    }
}

impl State {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn size(&self) -> (i32, i32) {
        self.canvas.as_ref().map(|c| (c.w, c.h)).unwrap_or(self.canvas_size)
    }

    fn header_h(&self) -> i32 {
        // The welcome has no header: its page is laid out where it's drawn.
        if self.welcome.is_some() { 0 } else { self.px(STRIP_H) }
    }

    /// How far the page coming in still has to go, from 1 as it starts to 0 when it's there.
    /// No page change yet: nothing is moving.
    fn page_left(&self) -> f32 {
        1.0 - self.anims.map.get(&Key::Page).map_or(1.0, |a| a.value)
    }

    /// How far the welcome's page is pushed sideways as it slides in: anything above the foot.
    fn page_dx(&self, y: i32) -> i32 {
        let Some(w) = &self.welcome else { return 0 };
        if y >= footer_top(self) {
            return 0;
        }
        (self.page_left() * self.px(8.0) as f32 * if w.forward { 1.0 } else { -1.0 }).round() as i32
    }

    /// How far down the page is drawn: scrolled up by `scroll`, and a few pixels low while a
    /// new page rises into place.
    fn page_dy(&self) -> i32 {
        let rise = if self.welcome.is_some() { 0 } else { (self.page_left() * self.px(PAGE_RISE) as f32).round() as i32 };
        self.header_h() - self.scroll.round() as i32 + rise
    }

    fn view_h(&self) -> i32 {
        self.size().1 - self.header_h()
    }

    fn max_scroll(&self) -> f32 {
        (self.scene.height - self.view_h()).max(0) as f32
    }

    /// A page rectangle where it is in the window now.
    fn on_screen(&self, r: IRect) -> IRect {
        r.offset(self.page_dx(r.y), self.page_dy())
    }

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    /// Something changed what's on the page.
    fn restage(&mut self) {
        self.scene_stale = true;
        self.invalidate();
    }

    fn control(&self, ctl: Ctl) -> Option<&Control> {
        self.scene.controls.iter().find(|c| c.ctl == ctl)
    }
}

// --- Text -------------------------------------------------------------------------------------

/// Font sizes and weights, in pixels at 100%.
#[derive(Clone, Copy)]
struct Font {
    px: f32,
    weight: u32,
}

const TITLE: Font = Font { px: 22.0, weight: 600 };
const HEADING: Font = Font { px: 14.0, weight: 600 };
const LABEL: Font = Font { px: 13.0, weight: 500 };
const BODY: Font = Font { px: 13.0, weight: 400 };
const SMALL: Font = Font { px: 12.0, weight: 400 };
const STRONG: Font = Font { px: 13.0, weight: 500 };
const CAP: Font = Font { px: 12.0, weight: 500 };

impl State {
    fn measure(&self, text: &str, font: Font) -> (i32, i32) {
        self.font.measure_weight(text, font.px * self.scale, font.weight)
    }

    fn line_h(&self, font: Font) -> i32 {
        self.measure("Ag", font).1
    }

    fn draw_text(&self, pm: &mut PixmapMut, text: &str, font: Font, x: i32, y: i32, color: Rgba) {
        if text.is_empty() || color.a == 0 {
            return;
        }
        if let Some(mask) = self.font.mask_weight(text, font.px * self.scale, font.weight) {
            blend_mask(pm, x, y, &mask, color);
        }
    }

    fn draw_text_centered(&self, pm: &mut PixmapMut, text: &str, font: Font, r: IRect, color: Rgba) {
        let (w, h) = self.measure(text, font);
        self.draw_text(pm, text, font, r.x + (r.w - w) / 2, r.y + (r.h - h) / 2, color);
    }

    /// `text` in lines no wider than `width`.
    fn wrap(&self, text: &str, font: Font, width: i32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in text.split_whitespace() {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if !line.is_empty() && self.measure(&candidate, font).0 > width {
                lines.push(std::mem::replace(&mut line, word.to_string()));
            } else {
                line = candidate;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }

    /// `text` cut to fit `width`, with an ellipsis where it was cut.
    fn elide(&self, text: &str, font: Font, width: i32) -> String {
        if self.measure(text, font).0 <= width {
            return text.to_string();
        }
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let candidate: String = chars.iter().collect::<String>() + "\u{2026}";
            if self.measure(&candidate, font).0 <= width {
                return candidate;
            }
        }
        String::new()
    }
}

// --- Layout -----------------------------------------------------------------------------------

struct Layout<'a> {
    s: &'a State,
    scene: Scene,
    y: i32,
    x: i32,
    w: i32,
    /// Other descriptions the next row may show: it makes room for the longest.
    reserve: Vec<String>,
    /// Key caps for the next row.
    caps: Vec<String>,
    /// Keys for the next row to show large, in place of its label.
    lead: Option<String>,
}

impl Layout<'_> {
    fn px(&self, v: f32) -> i32 {
        self.s.px(v)
    }

    /// A group of rows under a heading. Rows are flat, split by hairlines; there are no cards.
    fn section(&mut self, title: &'static str) {
        self.scene.headings.push(Heading { text: title, x: self.x, y: self.y });
        self.y += self.px(30.0);
    }

    /// The page's name at its top.
    fn title(&mut self, title: &str) {
        self.text(title, TITLE, Tone::Text, 22.0);
    }

    /// Lines of text across the page, then `gap` below them.
    fn text(&mut self, text: &str, font: Font, tone: Tone, gap: f32) {
        let lines = self.s.wrap(text, font, self.w);
        let line_h = self.s.line_h(font);
        self.scene.notes.push(Note { x: self.x, y: self.y, lines: lines.clone(), tone, font });
        self.y += line_h * lines.len() as i32 + self.px(gap);
    }

    fn end_section(&mut self) {
        self.y += self.px(SECTION_GAP);
    }

    /// A note under the group just ended.
    fn note(&mut self, text: &str, tone: Tone) {
        self.y -= self.px(SECTION_GAP) - self.px(4.0);
        let lines = self.s.wrap(text, SMALL, self.w);
        let line_h = self.s.line_h(SMALL);
        self.scene.notes.push(Note { x: self.x, y: self.y, lines: lines.clone(), tone, font: SMALL });
        self.y += line_h * lines.len() as i32 + self.px(SECTION_GAP);
    }

    /// Rows reach past the text either side, so their hover has room round it, and their text
    /// and controls line up with the page's edges.
    fn row_x(&self) -> i32 {
        self.x - self.px(ROW_PAD)
    }

    fn row_w(&self) -> i32 {
        self.w + 2 * self.px(ROW_PAD)
    }

    /// A label and its description on the left, and a control on the right.
    fn row(&mut self, label: &str, desc: &str, tone: Tone, control: Option<(Ctl, Kind, i32, i32)>, toggles: bool) {
        let (x, w) = (self.row_x(), self.row_w());
        let pad = self.px(ROW_PAD);
        let (control_w, control_h) = control.as_ref().map_or((0, 0), |c| (c.2, c.3));
        let caps = std::mem::take(&mut self.caps);
        let caps_w = if caps.is_empty() { 0 } else { caps_width(self.s, &caps) + self.px(20.0) };
        let text_w = w - 2 * pad - control_w - caps_w - if control.is_some() { self.px(28.0) } else { 0 };
        // On a small, crowded screen a wide control leaves the words no room: it goes under them.
        let stack = control.is_some() && text_w < self.px(180.0);
        // Stacked, the caps go on the control's line, before it, and the words take the width.
        let text_w = if stack { w - 2 * pad } else { text_w };
        let desc_lines = if desc.is_empty() { Vec::new() } else { self.s.wrap(desc, SMALL, text_w) };
        let reserved = std::mem::take(&mut self.reserve).iter().map(|d| self.s.wrap(d, SMALL, text_w).len()).max().unwrap_or(0);
        let lines = desc_lines.len().max(reserved) as i32;
        let lead = self.lead.take();
        let mut h = if lines == 0 { self.px(46.0) } else { desc_top(self.s, lead.is_some()) + self.s.line_h(SMALL) * lines + self.px(12.0) };
        let below = self.y + h - self.px(2.0);
        if let Some((_, _, _, ch)) = &control {
            h = if stack { h + ch + self.px(12.0) } else { h.max(ch + self.px(24.0)) };
        }
        let rect = IRect::new(x, self.y, w, h);
        let ctl = control.as_ref().map(|c| c.0);
        let caps_on = !matches!(control, Some((_, Kind::Toggle(false), _, _)));
        if let Some((ctl, kind, cw, ch)) = control {
            let r = if stack { IRect::new(x + pad + caps_w, below, cw, ch) } else { IRect::new(x + w - pad - cw, self.y + (h - ch) / 2, cw, ch) };
            self.scene.controls.push(Control { ctl, rect: r, kind });
        }
        let (caps_right, caps_dy) = if stack {
            (x + pad + caps_w - self.px(20.0), below - self.y + control_h / 2)
        } else {
            (x + w - pad - control_w - self.px(20.0), h / 2)
        };
        self.scene.rows.push(Row { rect, label: label.to_string(), label_x: x + pad, desc: desc_lines, tone, ctl, toggles, icon: None, caps, caps_right, caps_dy, caps_on, lead });
        self.y += h + self.px(1.0);
    }

    /// A switch for the keys `lead`, which it shows large in place of a label.
    fn key_toggle(&mut self, lead: &str, label: &str, desc: &str, tone: Tone, ctl: Ctl, on: bool) {
        self.lead = Some(lead.to_string());
        self.toggle(label, desc, tone, ctl, on);
    }

    fn toggle(&mut self, label: &str, desc: &str, tone: Tone, ctl: Ctl, on: bool) {
        let (w, h) = (self.px(32.0), self.px(18.0));
        self.row(label, desc, tone, Some((ctl, Kind::Toggle(on), w, h)), true);
    }

    fn segments(&mut self, label: &str, desc: &str, ctl: Ctl, segs: Vec<Seg>, selected: usize, seg_w: f32) {
        let seg_w = self.px(seg_w);
        let w = seg_w * segs.len() as i32 + 2 * self.px(SEG_INSET);
        let h = self.px(26.0) + 2 * self.px(SEG_INSET);
        self.row(label, desc, Tone::Subtle, Some((ctl, Kind::Segments { segs, selected, seg_w }, w, h)), false);
    }

    /// A label and description with a line of controls under them, for things that need room.
    fn stacked(&mut self, label: &str, desc: &str, tone: Tone, ctl: Ctl, controls: Vec<(Ctl, Kind, i32)>, extra_h: i32) -> IRect {
        let (x, w) = (self.row_x(), self.row_w());
        let pad = self.px(ROW_PAD);
        let desc_lines = self.s.wrap(desc, SMALL, w - 2 * pad);
        let top = self.y + self.px(31.0) + self.s.line_h(SMALL) * desc_lines.len() as i32 + self.px(10.0);
        let ch = self.px(CONTROL_H);
        let gap = self.px(8.0);
        // Fixed widths first; the one given 0 takes what's left.
        let fixed: i32 = controls.iter().map(|c| c.2).sum::<i32>() + gap * (controls.len() as i32 - 1);
        let mut cx = x + pad;
        for (c, kind, cw) in controls {
            let cw = if cw == 0 { w - 2 * pad - fixed } else { cw };
            self.scene.controls.push(Control { ctl: c, rect: IRect::new(cx, top, cw, ch), kind });
            cx += cw + gap;
        }
        let h = top + ch + extra_h + self.px(14.0) - self.y;
        let rect = IRect::new(x, self.y, w, h);
        self.scene.rows.push(Row { rect, label: label.to_string(), label_x: x + pad, desc: desc_lines, tone, ctl: Some(ctl), toggles: false, icon: None, caps: Vec::new(), caps_right: 0, caps_dy: 0, caps_on: true, lead: None });
        self.y += h + self.px(1.0);
        IRect::new(x + pad, top + ch, w - 2 * pad, extra_h)
    }
}

/// How far below a row's top its description starts: under its label, or under large keys.
fn desc_top(s: &State, lead: bool) -> i32 {
    if lead { s.px(LEAD_TOP + LEAD_CAP_H + 8.0) } else { s.px(31.0) }
}

fn layout(s: &State) -> Scene {
    if let Some(w) = &s.welcome {
        return welcome_layout(s, w.page);
    }
    let (width, _) = s.size();
    let x = s.px(NAV_W) + s.px(MARGIN);
    let mut l = Layout { s, scene: Scene::default(), y: s.px(6.0), x, w: width - x - s.px(MARGIN), reserve: Vec::new(), caps: Vec::new(), lead: None };
    l.title(TABS[s.page]);
    match s.page {
        0 => general_page(&mut l),
        1 => shortcuts_page(&mut l),
        2 => capturing_page(&mut l),
        _ => saving_page(&mut l),
    }
    l.y += s.px(8.0);
    l.scene.height = l.y;
    l.scene
}

fn general_page(l: &mut Layout) {
    let s = l.s;
    l.section("Startup and updates");
    l.toggle(&format!("Start {} when I sign in", crate::util::APP_NAME), "It waits quietly in the tray.", Tone::Subtle, Ctl::Autostart, s.autostart);
    update_rows(l);
    l.end_section();

    l.section("Appearance");
    let accent = usize::from(s.settings.accent == prism_core::settings::Accent::Violet);
    let accent_desc = |i: usize| if i == 0 { "The colour you chose in Windows, under Personalization.".to_string() } else { format!("{}'s own violet, from its icon.", crate::util::APP_NAME) };
    l.reserve = (0..2).map(&accent_desc).collect();
    l.segments("Accent colour", &accent_desc(accent), Ctl::Accent, vec![Seg::Text("Windows"), Seg::Text("Violet")], accent, 72.0);
    l.end_section();

    // Import, after the settings: it's a one-off, offered first in the welcome.
    if !s.imports.is_empty() {
        l.section("Import");
        import_rows(l);
        l.end_section();
    }

    l.section("About");
    let w = s.measure("Open GitHub", STRONG).0 + s.px(28.0);
    let hint = prism_core::report::hint(env!("CARGO_PKG_VERSION"), &crate::system::windows_name());
    l.row("Report a problem", &hint, Tone::Subtle, Some((Ctl::Report, Kind::Button { label: "Open GitHub", ghost: false }, w, s.px(CONTROL_H))), false);
    l.end_section();
}

fn shortcuts_page(l: &mut Layout) {
    let s = l.s;
    // Windows' own capture keys first, then Prism's.
    l.section("Capture keys");
    windows_key_rows(l);
    for slot in 0..SHORTCUTS.len() {
        shortcut_row(l, slot);
    }
    l.end_section();
    l.note(SHORTCUTS_NOTE, Tone::Muted);

    // Tool letters, in a grid.
    l.section("Tool letters");
    let reset_w = s.measure("Reset to defaults", CAP).0 + s.px(24.0);
    let heading_y = l.scene.headings.last().map(|h| h.y).unwrap_or(0);
    l.scene.controls.push(Control {
        ctl: Ctl::ResetToolKeys,
        rect: IRect::new(l.x + l.w - reset_w, heading_y - s.px(4.0), reset_w, s.px(26.0)),
        kind: Kind::Button { label: "Reset to defaults", ghost: false },
    });
    let (gx, gw) = (l.row_x(), l.row_w());
    let gap = s.px(4.0);
    let key = s.px(28.0);
    // As many columns as fit the longest name beside its key: fewer on a small, crowded screen.
    let widest = Tool::ALL.iter().map(|t| s.measure(t.label(), LABEL).0).max().unwrap_or(0);
    let need = s.px(ROW_PAD) * 2 + s.px(28.0) + widest + s.px(12.0) + key;
    let columns = (1..=TOOL_COLUMNS).rev().find(|n| (gw - gap * (n - 1)) / n >= need).unwrap_or(1);
    let cell_w = (gw - gap * (columns - 1)) / columns;
    let cell_h = s.px(44.0);
    for (i, tool) in Tool::ALL.iter().enumerate() {
        let (col, row) = (i as i32 % columns, i as i32 / columns);
        let rect = IRect::new(gx + col * (cell_w + gap), l.y + row * (cell_h + s.px(1.0)), cell_w, cell_h);
        let pad = s.px(ROW_PAD);
        l.scene.controls.push(Control {
            ctl: Ctl::ToolKey(i),
            rect: IRect::new(rect.right() - pad - key, rect.y + (cell_h - key) / 2, key, key),
            kind: Kind::ToolKey(i),
        });
        l.scene.rows.push(Row {
            rect,
            label: tool.label().to_string(),
            label_x: rect.x + pad + s.px(28.0),
            desc: Vec::new(),
            tone: Tone::Subtle,
            ctl: Some(Ctl::ToolKey(i)),
            toggles: false,
            icon: Some(*tool),
            caps: Vec::new(),
            caps_right: 0,
            caps_dy: 0,
            caps_on: true,
            lead: None,
        });
    }
    let rows = (Tool::ALL.len() as i32 + columns - 1) / columns;
    l.y += rows * (cell_h + s.px(1.0));
    l.end_section();
    match (&s.tool_note, s.tool_listening) {
        (Some(problem), _) => l.note(problem, Tone::Warning),
        (None, Some(_)) => l.note(TOOL_LISTENING, Tone::Accent),
        (None, None) => l.note(TOOLS_NOTE, Tone::Muted),
    }
}

fn capturing_page(l: &mut Layout) {
    let s = l.s;
    let set = &s.settings;
    l.section("While you select");
    l.toggle(LIVE_LABEL, LIVE_DESC, Tone::Subtle, Ctl::LiveCapture, set.live_capture);
    l.toggle("Show the magnifier", "A close-up of the pixels under the pointer, with their colour. Press C to copy the colour.", Tone::Subtle, Ctl::Magnifier, set.magnifier);
    l.toggle("Include the mouse pointer", "In region and screen captures.", Tone::Subtle, Ctl::Cursor, set.capture_cursor);
    l.end_section();

    l.section("After you select");
    let quick = QUICK.iter().position(|(_, q)| *q == set.quick_finish).unwrap_or(0);
    l.reserve = (0..QUICK.len()).map(quick_desc).collect();
    l.segments("Finish straight away", &quick_desc(quick), Ctl::QuickFinish, QUICK.iter().map(|(n, _)| Seg::Text(n)).collect(), quick, 60.0);
    let chosen = auto_tool_choice(set.auto_tool);
    let shown = match s.hover {
        Some((Ctl::AutoTool, part)) => part,
        _ => chosen,
    };
    l.reserve = (0..Tool::ALL.len()).map(tool_desc).collect();
    l.segments("Pick up a tool", &tool_desc(shown), Ctl::AutoTool, Tool::ALL.iter().map(|t| Seg::Icon(*t)).collect(), chosen, 30.0);
    toolbar_row(l);
    l.end_section();

    l.section("When you're done");
    let finish = FINISH_KEYS.iter().position(|(_, k)| *k == set.finish_key).unwrap_or(0);
    l.reserve = (0..FINISH_KEYS.len()).map(|i| finish_desc(i).to_string()).collect();
    l.segments("Finish with", finish_desc(finish), Ctl::FinishKey, FINISH_KEYS.iter().map(|(n, _)| Seg::Text(n)).collect(), finish, 60.0);
    enter_row(l);
    l.toggle("Also save what you copy", "Copied captures go to your folder too, so nothing is lost.", Tone::Subtle, Ctl::SaveCopies, set.save_copies);
    l.end_section();

    l.section("Drawing");
    let colors = color_choices(&s.settings);
    let color = s.settings.start_color.and_then(|c| colors.iter().position(|x| *x == c)).map_or(0, |i| i + 1);
    let shown = match s.hover {
        Some((Ctl::StartColor, part)) => part,
        _ => color,
    };
    let color_desc = |i: usize| match i.checked_sub(1).and_then(|i| colors.get(i)) {
        None => "Each capture starts with the colour you drew with last.".to_string(),
        Some(c) => format!("Each capture starts in {}. Keys 1 to 8 still change it as you draw.", color_name(*c)),
    };
    l.reserve = (0..=colors.len()).map(color_desc).collect();
    let segs = std::iter::once(Seg::Text("Last")).chain(colors.iter().map(|c| Seg::Swatch(*c))).collect();
    l.segments("Start with this colour", &color_desc(shown), Ctl::StartColor, segs, color, 32.0);
    let widths = width_choices(&s.settings);
    let width = s.settings.start_width.and_then(|w| widths.iter().position(|x| (*x - w).abs() < 0.01)).map_or(0, |i| i + 1);
    let shown = match s.hover {
        Some((Ctl::StartWidth, part)) => part,
        _ => width,
    };
    let width_desc = |i: usize| match i.checked_sub(1).and_then(|i| widths.get(i)) {
        None => "Each capture starts with the size you drew with last.".to_string(),
        Some(w) => format!("Each capture starts at size {}. The scroll wheel still changes it as you draw.", *w as i32),
    };
    l.reserve = (0..=widths.len()).map(width_desc).collect();
    let segs = std::iter::once(Seg::Text("Last")).chain(widths.iter().map(|w| Seg::Dot(*w))).collect();
    l.segments("Start with this size", &width_desc(shown), Ctl::StartWidth, segs, width, 32.0);
    let smooth = SMOOTHING.iter().position(|(_, m)| *m == set.smoothing).unwrap_or(2);
    l.reserve = (0..SMOOTHING.len()).map(|i| smoothing_desc(i).to_string()).collect();
    l.segments("Smooth freehand lines", smoothing_desc(smooth), Ctl::Smoothing, SMOOTHING.iter().map(|(n, _)| Seg::Text(n)).collect(), smooth, 60.0);
    l.end_section();
}

fn saving_page(l: &mut Layout) {
    let s = l.s;
    l.section("Where captures go");
    let browse_w = s.measure("Browse\u{2026}", STRONG).0 + s.px(28.0);
    let open_w = s.measure("Open folder", STRONG).0 + s.px(28.0);
    l.stacked(
        "Folder",
        "Left empty, captures go to your Screenshots folder.",
        Tone::Subtle,
        Ctl::Folder,
        vec![
            (Ctl::Folder, Kind::Field(Field::Folder), 0),
            (Ctl::Browse, Kind::Button { label: "Browse\u{2026}", ghost: false }, browse_w),
            (Ctl::OpenFolder, Kind::Button { label: "Open folder", ghost: false }, open_w),
        ],
        0,
    );
    let chips_h = s.px(38.0);
    let below = l.stacked("File name", "The date, time and size fill in when you save.", Tone::Subtle, Ctl::FileName, vec![(Ctl::FileName, Kind::Field(Field::FileName), 0)], chips_h);
    let chip_h = s.px(24.0);
    let mut cx = below.x;
    for (i, (name, _)) in CHIPS.iter().enumerate() {
        let w = s.measure(&format!("+ {name}"), CAP).0 + s.px(20.0);
        l.scene.controls.push(Control {
            ctl: Ctl::Chip(i),
            rect: IRect::new(cx, below.y + s.px(10.0), w, chip_h),
            kind: Kind::Button { label: CHIPS[i].0, ghost: true },
        });
        cx += w + s.px(6.0);
    }
    l.end_section();

    l.section("Popups");
    l.toggle("Show a popup after copying or saving", "A small card with a thumbnail. Click it to show the file.", Tone::Subtle, Ctl::Notify, s.settings.notify);
    let spot = POPUP_POSITIONS.iter().position(|(_, p)| *p == s.settings.popup_position).unwrap_or(5);
    let shown = match s.hover {
        Some((Ctl::PopupPosition, part)) => part,
        _ => spot,
    };
    let (pw, ph) = (s.px(84.0), s.px(60.0));
    l.reserve = (0..POPUP_POSITIONS.len()).map(where_desc).collect();
    l.row("Where popups appear", &where_desc(shown), Tone::Subtle, Some((Ctl::PopupPosition, Kind::Picker(spot), pw, ph)), false);
    l.end_section();
}

/// Where the update has got to, as this window shows it: a preview's stand-in, or the real
/// thing as it is this moment.
fn update_phase(s: &State) -> crate::update::Phase {
    use crate::update::Phase;
    PREVIEW_UPDATE.with(|p| p.borrow().clone()).unwrap_or_else(|| if s.preview { Phase::Idle } else { crate::update::phase() })
}

/// The update button's part (see `State::update_drawn`) when it was scrolled out of view in
/// the last picture drawn, so nobody has seen what it says. No press is taken as one of it.
const UNSEEN: usize = usize::MAX;

/// What a press of the update button is to do.
#[derive(Clone, Copy, Debug, PartialEq)]
enum UpdatePress {
    Install,
    Look,
    OpenPage,
    /// Already on its way.
    Nothing,
    /// The button has become the other one since it was pressed.
    Stale,
}

/// What a press of the update button does, with the update at `phase`. Installing closes
/// Prism, so it's done only when "Install now" is what was pressed, and looking for a version
/// only when that was. Which of the two a press was made of comes with it as `part` (see
/// [`button_part`]): a screen reader's from the node it asked, a click's and the keyboard's
/// from the button in the picture on the screen (see `State::update_drawn`). The update
/// moves on by itself, so by now the button may be the other one. Such a press is stale.
fn update_press(part: usize, phase: &crate::update::Phase) -> UpdatePress {
    use crate::update::Phase;
    if part != usize::from(matches!(phase, Phase::Ready(_))) {
        return UpdatePress::Stale;
    }
    match phase {
        Phase::Ready(_) => UpdatePress::Install,
        Phase::Idle | Phase::UpToDate | Phase::Failed(_) => UpdatePress::Look,
        Phase::Available(_) => UpdatePress::OpenPage,
        Phase::Checking | Phase::Downloading(_) | Phase::Installing => UpdatePress::Nothing,
    }
}

/// Whether a key press is one to pass over: Enter or Space still held down, with the keyboard
/// on the update button. The button changes under a held key, "Downloading…" into "Install
/// now", and installing takes a press of its own.
fn held_on_update(s: &State, vk: u16, repeat: bool) -> bool {
    repeat && (vk == VK_RETURN.0 || vk == VK_SPACE.0) && s.focus == Some(Ctl::Update)
}

/// Updates: the switch for looking by itself, and where an update has got to, with what to do
/// next on the right.
fn update_rows(l: &mut Layout) {
    use crate::update::Phase;
    let s = l.s;
    l.toggle(
        "Check for updates",
        "Shortly after Prism starts, and once a day. A new version downloads in the background, then asks before it installs.",
        Tone::Subtle,
        Ctl::CheckUpdates,
        s.settings.check_updates,
    );
    let phase = update_phase(s);
    let button = |label: &'static str| Kind::Button { label, ghost: false };
    let ready = |v: &str| format!("Prism {v} is ready. Installing takes a few seconds, then Prism opens again.");
    let (desc, tone, kind) = match &phase {
        Phase::Idle => ("Look for a newer version now.".to_string(), Tone::Subtle, button("Check now")),
        Phase::Checking => ("Looking for a newer version\u{2026}".to_string(), Tone::Subtle, button("Checking\u{2026}")),
        Phase::UpToDate => ("You have the latest version.".to_string(), Tone::Subtle, button("Check now")),
        Phase::Downloading(v) => (format!("Downloading Prism {v}\u{2026}"), Tone::Accent, button("Downloading\u{2026}")),
        Phase::Ready(v) => (ready(v), Tone::Accent, Kind::Primary { label: "Install now" }),
        Phase::Available(v) => (format!("Prism {v} is out. This copy can't update itself, so get it from GitHub."), Tone::Accent, button("Get it")),
        Phase::Installing => ("Installing\u{2026}".to_string(), Tone::Accent, button("Installing\u{2026}")),
        Phase::Failed(e) => (e.clone(), Tone::Warning, button("Try again")),
    };
    // As wide as the widest it can say, so it doesn't jump as the update moves on.
    let w = ["Downloading\u{2026}", "Install now", "Check now"].iter().map(|t| s.measure(t, STRONG).0).max().unwrap_or(0) + s.px(36.0);
    l.reserve = vec![ready("10.10.10")];
    l.row(&format!("Prism {}", env!("CARGO_PKG_VERSION")), &desc, tone, Some((Ctl::Update, kind, w, s.px(CONTROL_H))), false);
}

/// The other screenshot apps found, named as a sentence would: "ShareX and Greenshot".
fn found_names(s: &State) -> String {
    let names: Vec<&str> = s.imports.iter().map(|o| o.app.name()).collect();
    match names.split_last() {
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// Bringing settings over from another screenshot app: which app, from a list of the ones found,
/// and what that would change, with the button that does it, or puts it back. Nothing when no
/// other app was found.
fn import_rows(l: &mut Layout) {
    let s = l.s;
    let Some(other) = s.imports.get(s.import_pick) else { return };
    let name = other.app.name();
    let list_w = s.imports.iter().map(|o| s.measure(o.app.name(), STRONG).0).max().unwrap_or(0) + s.px(64.0);
    let found = if s.imports.len() == 1 { format!("Prism found {name} on this PC.") } else { format!("Prism found {} on this PC.", found_names(s)) };
    l.row("Import from", &found, Tone::Subtle, Some((Ctl::ImportFrom, Kind::Dropdown { label: name }, list_w.max(s.px(150.0)), s.px(CONTROL_H))), false);

    let button_w = ["Import", "Undo"].iter().map(|t| s.measure(t, STRONG).0).max().unwrap_or(0) + s.px(44.0);
    let button = |label: &'static str| Some((Ctl::Import, Kind::Button { label, ghost: false }, button_w, s.px(CONTROL_H)));
    if s.import_undo.as_ref().is_some_and(|(at, _)| *at == s.import_pick) {
        l.row("Imported", &format!("Your {name} settings are in. Undo puts back what you had before."), Tone::Accent, button("Undo"), false);
        return;
    }
    let changes = other.found.changes(&s.settings, crate::util::now_stamp());
    if changes.is_empty() {
        l.row("Nothing to change", &format!("Prism already works the way {name} is set up."), Tone::Subtle, None, false);
        return;
    }
    let mut desc = prism_core::import::sentence(&changes);
    if other.running {
        desc.push_str(&format!(" Quit {name} afterwards, so the two don't share shortcuts."));
    }
    l.row("What changes", &desc, Tone::Subtle, button("Import"), false);
}

/// Opens the list of apps under its dropdown, and picks the one chosen.
fn pick_import(s: &mut State) {
    let Some(rect) = s.control(Ctl::ImportFrom).map(|c| s.on_screen(c.rect)) else { return };
    let names: Vec<&str> = s.imports.iter().map(|o| o.app.name()).collect();
    let mut corner = POINT { x: rect.x, y: rect.bottom() + s.px(4.0) };
    unsafe {
        let _ = ClientToScreen(s.hwnd, &mut corner);
    }
    if let Some(i) = crate::tray::choose(s.hwnd, &names, s.import_pick, corner.x, corner.y) {
        s.import_pick = i;
        s.restage();
    }
}

/// Brings the chosen app's settings over, or, if they were the last brought over, puts back what
/// was there before.
fn import_or_undo(s: &mut State) {
    let i = s.import_pick;
    let applied = match s.import_undo.take() {
        Some((at, before)) if at == i => commit(s, |settings| prism_core::import::undo(&before, settings)),
        earlier => {
            let Some(found) = s.imports.get(i).map(|o| o.found.clone()) else {
                s.import_undo = earlier;
                return;
            };
            let before = s.settings.clone();
            let stamp = crate::util::now_stamp();
            let applied = commit(s, |settings| {
                found.apply(settings, stamp);
            });
            s.import_undo = Some((i, before));
            applied
        }
    };
    // Say on the shortcuts themselves if any couldn't be taken, as when they're set there.
    s.slot_notes = Default::default();
    for (at, problem) in &applied.hotkey_problems {
        if let Some(note) = s.slot_notes.get_mut(*at) {
            *note = Some(format!("{problem}. Click to try another."));
        }
    }
    note_key_trouble(s, &applied);
    s.restage();
}

/// Keeps what went wrong with Snipping Tool's keys, for their rows to say. A key whose switch
/// didn't move keeps what it said before.
fn note_key_trouble(s: &mut State, applied: &Applied) {
    for (key, how) in &applied.windows_keys {
        s.key_trouble.retain(|(other, _)| other != key);
        if s.settings.takes(*key) && *how != app::Takeover::Done {
            s.key_trouble.push((*key, *how));
        }
    }
    s.print_screen_problem = applied.hotkey_problems.iter().find(|(at, _)| *at == app::PRINT_SCREEN_SLOT).map(|(_, problem)| {
        format!("{problem}. Sign out and back in once, then try again, so Windows lets go of it.")
    });
}

thread_local! {
    /// The DPI a preview is drawn at, when it's told one.
    static PREVIEW_DPI: Cell<Option<u32>> = const { Cell::new(None) };
    /// Where the update has got to, as a preview shows it.
    static PREVIEW_UPDATE: std::cell::RefCell<Option<crate::update::Phase>> = const { std::cell::RefCell::new(None) };
}

/// The update has moved on: Settings shows it.
pub fn refresh() {
    if let Some(hwnd) = CURRENT.with(|c| c.get())
        && with_state(hwnd, |s| s.restage()).is_none()
    {
        // Settings is in the middle of something, such as the click that asked for the update.
        // It hears about it once that's done.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_RESTAGE, WPARAM(0), LPARAM(0));
        }
    }
}

/// The settings changed outside the windows that show them: the file was edited, or could be read
/// at last. They take them over once whoever noticed is done.
pub fn settings_changed() {
    for hwnd in [CURRENT.with(|c| c.get()), CURRENT_WELCOME.with(|c| c.get())].into_iter().flatten() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_SETTINGS, WPARAM(0), LPARAM(0));
        }
    }
}

/// Show `now` in place of the settings the window had. A text box that's open and hasn't been
/// typed in takes the new text too: it would otherwise save the old over it when it closes.
fn take_settings(s: &mut State, now: Settings) {
    if s.settings == now {
        return;
    }
    let untouched = s.editing.filter(|field| edit_text(s.edit) == field_value(s, *field));
    s.settings = now;
    if let Some(field) = untouched {
        let value = field_value(s, field);
        if edit_text(s.edit) != value {
            unsafe {
                let _ = SetWindowTextW(s.edit, PCWSTR(wide(&value).as_ptr()));
            }
        }
    }
    apply_palette(s);
    s.restage();
}

/// A switch for each of Snipping Tool's keys, with what it's doing now. The welcome shows the
/// keys large, as the answers to its question. In Settings, what Win+S does comes after
/// Win+Shift+S, since Windows lets go of the two together.
fn windows_key_rows(l: &mut Layout) {
    let s = l.s;
    for key in WindowsKey::ALL {
        let on = s.settings.takes(key);
        let (desc, tone) = key_state(s, key);
        let label = format!("{} opens Prism", spoken(key.keys()));
        if s.welcome.is_some() {
            l.key_toggle(key.keys(), &label, &desc, tone, Ctl::TakeKey(key), on);
            continue;
        }
        l.caps = vec![key.keys().to_string()];
        l.toggle(&label, &desc, tone, Ctl::TakeKey(key), on);
        if key == WindowsKey::WinShiftS && on {
            let search = if s.settings.win_s_search { SEARCH_ON } else { SEARCH_OFF };
            l.caps = vec!["Win+S".to_string()];
            l.toggle("Win+S opens Windows Search", search, Tone::Subtle, Ctl::WinSearch, s.settings.win_s_search);
        }
    }
}

/// What one of Snipping Tool's keys is doing now, or what went wrong with it.
fn key_state(s: &State, key: WindowsKey) -> (String, Tone) {
    let trouble = s.key_trouble.iter().find(|(other, _)| *other == key).map(|(_, how)| *how);
    if s.settings.takes(key) {
        match trouble {
            Some(app::Takeover::NotNoted(app::NotNoted::Unread)) => return (KEY_UNREAD.to_string(), Tone::Warning),
            Some(app::Takeover::NotNoted(app::NotNoted::Unsaved)) => return (KEY_NOT_NOTED.to_string(), Tone::Warning),
            _ => {}
        }
        if key == WindowsKey::PrintScreen
            && let Some(problem) = &s.print_screen_problem
        {
            return (problem.clone(), Tone::Warning);
        }
        if trouble.is_some() {
            return (KEY_FAILED.to_string(), Tone::Warning);
        }
        let waiting = key == WindowsKey::WinShiftS && !s.preview && app::snip_key_waiting();
        return (if waiting { KEY_WAITING } else { KEY_ON }.to_string(), Tone::Subtle);
    }
    // Asked of the app each time, as it's the app that knows: it's still so after a restart,
    // and stops being so the moment Windows lets the setting be put back.
    if !s.preview && app::key_hand_back_owed(key) {
        return (KEY_OWED.to_string(), Tone::Warning);
    }
    let off = match key {
        WindowsKey::WinShiftS if crate::system::win_s_keys_off() => WIN_SHIFT_S_DEAD,
        WindowsKey::WinShiftS => WIN_SHIFT_S_OFF,
        WindowsKey::PrintScreen if crate::system::snipping_owns_printscreen() => PRINT_SCREEN_OFF,
        WindowsKey::PrintScreen => PRINT_SCREEN_COPIES,
    };
    (off.to_string(), Tone::Subtle)
}

/// One of Prism's shortcuts, recorded by clicking it and pressing keys.
fn shortcut_row(l: &mut Layout, slot: usize) {
    let s = l.s;
    let (mut label, mut about) = SHORTCUTS[slot];
    if slot == 0 && s.welcome.is_some() {
        // There it's one of the answers to which keys open Prism.
        (label, about) = OWN_SHORTCUT;
    }
    let (desc, tone) = if s.recording == Some(slot) {
        (RECORDING_NOTE.to_string(), Tone::Accent)
    } else if let Some(problem) = &s.slot_notes[slot] {
        (problem.clone(), Tone::Warning)
    } else {
        (about.to_string(), Tone::Subtle)
    };
    let (w, h) = (s.px(250.0), s.px(CONTROL_H));
    l.row(label, &desc, tone, Some((Ctl::Recorder(slot), Kind::Recorder(slot), w, h)), false);
}

/// "Where the toolbar goes", with the spot pointed at described.
fn toolbar_row(l: &mut Layout) {
    let s = l.s;
    let place = TOOLBAR_PLACES.iter().position(|(_, p)| *p == s.settings.toolbar_place).unwrap_or(7);
    let shown = match s.hover {
        Some((Ctl::ToolbarPlace, part)) => part,
        _ => place,
    };
    l.reserve = (0..TOOLBAR_PLACES.len()).map(toolbar_desc).collect();
    l.row("Where the toolbar goes", &toolbar_desc(shown), Tone::Subtle, Some((Ctl::ToolbarPlace, Kind::BarPicker(place), s.px(84.0), s.px(60.0))), false);
}

fn enter_row(l: &mut Layout) {
    let enter = ENTER.iter().position(|(_, a)| *a == l.s.settings.enter_action).unwrap_or(0);
    l.reserve = (0..ENTER.len()).map(|i| enter_desc(i).to_string()).collect();
    l.segments("Finishing does", enter_desc(enter), Ctl::EnterAction, ENTER.iter().map(|(n, _)| Seg::Text(n)).collect(), enter, 64.0);
}

const LIVE_LABEL: &str = "Keep the screen live while you select";
const LIVE_DESC: &str = "Videos and animations keep playing, and the screen is captured as you let go. Off, it freezes the moment you press the shortcut.";

// --- The welcome ------------------------------------------------------------------------------
//
// A rail on the left with the logo and the steps, one page at a time on the right, and Back and
// Next at the foot. It's Settings underneath, so its switches, choices and shortcut fields are
// the same ones, and save the same way.

/// The welcome's pages, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Welcome,
    /// Only when another screenshot app is found.
    Import,
    Shortcut,
    Capturing,
    Done,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Step::Welcome => "Welcome",
            Step::Import => "Import",
            Step::Shortcut => "Keys",
            Step::Capturing => "Capturing",
            Step::Done => "Done",
        }
    }
}

/// The welcome's pages: Import comes second, and only when there's something to import from.
fn welcome_steps(s: &State) -> Vec<Step> {
    let mut steps = vec![Step::Welcome];
    if !s.imports.is_empty() {
        steps.push(Step::Import);
    }
    steps.extend([Step::Shortcut, Step::Capturing, Step::Done]);
    steps
}
const WELCOME_W: f32 = 820.0;
const WELCOME_H: f32 = 580.0;
const RAIL_W: f32 = 236.0;
const SIDE: f32 = 44.0;
const PAGE_TOP: f32 = 44.0;
const FOOTER_H: f32 = 70.0;
const LOGO: f32 = 64.0;
const BUTTON_W: f32 = 128.0;
const LOGO_MS: f32 = 800.0;

const BIG_CAP_H: f32 = 52.0;
/// The keys the welcome offers, and how far below their row's top they are.
const LEAD_CAP_H: f32 = 30.0;
const LEAD_TOP: f32 = 14.0;

fn rail_w(s: &State) -> i32 {
    s.px(RAIL_W)
}

fn footer_top(s: &State) -> i32 {
    s.size().1 - s.px(FOOTER_H)
}

fn content_x(s: &State) -> i32 {
    rail_w(s) + s.px(SIDE)
}

fn content_w(s: &State) -> i32 {
    s.size().0 - content_x(s) - s.px(SIDE)
}

/// A shortcut as it reads in a sentence.
fn spoken(keys: &str) -> String {
    keys.replace("PrintScreen", "Print Screen")
}

/// The keys that capture a region: the main one, to show large, and the others that do the same.
fn capture_keys(s: &State) -> (String, Vec<String>) {
    let mut keys = app::region_key_list(&s.settings);
    if keys.is_empty() {
        return (String::new(), Vec::new());
    }
    let main = keys.remove(0);
    (main, keys)
}

fn welcome_layout(s: &State, page: usize) -> Scene {
    let mut l = Layout { s, scene: Scene::default(), y: s.px(PAGE_TOP), x: content_x(s), w: content_w(s), reserve: Vec::new(), caps: Vec::new(), lead: None };
    let title_gap = 6.0;
    let step = welcome_steps(s).get(page).copied().unwrap_or(Step::Done);
    match step {
        Step::Welcome => {
            l.text(&format!("Welcome to {}", crate::util::APP_NAME), TITLE, Tone::Text, title_gap);
            l.text("Capture the screen, mark it up right where you took it, and copy or save it with one key.", BODY, Tone::Subtle, 22.0);
            l.row("Choose what to capture", "Drag over a region, or click a window. F takes the whole screen.", Tone::Subtle, None, false);
            l.row("Mark it up in place", "Arrows, boxes, text, numbered steps and blur, from the toolbar beside it.", Tone::Subtle, None, false);
            l.row("Kept on this PC", "No account and nothing sent anywhere. Captures go only where you copy or save them.", Tone::Subtle, None, false);
            l.end_section();
        }
        Step::Import => {
            l.text("Coming from another app?", TITLE, Tone::Text, title_gap);
            let found = found_names(s);
            l.text(&format!("Bring your shortcuts and choices over from {found}, or skip this. You can import later from Settings too."), BODY, Tone::Subtle, 22.0);
            import_rows(&mut l);
            l.end_section();
        }
        Step::Shortcut => {
            l.text("Which keys should open Prism?", TITLE, Tone::Text, title_gap);
            l.text("Pick as many as you like. They capture a region or a window from any app, and turning one off gives it back to Windows.", BODY, Tone::Subtle, 22.0);
            windows_key_rows(&mut l);
            shortcut_row(&mut l, 0);
            l.end_section();
            l.note("The other shortcuts, for the whole screen, copying text and the last region, are in Settings, under Shortcuts.", Tone::Muted);
        }
        Step::Capturing => {
            l.text("How you like to capture", TITLE, Tone::Text, title_gap);
            l.text("Change any of these later in Settings.", BODY, Tone::Subtle, 18.0);
            enter_row(&mut l);
            l.toggle(LIVE_LABEL, LIVE_DESC, Tone::Subtle, Ctl::LiveCapture, s.settings.live_capture);
            toolbar_row(&mut l);
            l.toggle(&format!("Start {} when I sign in", crate::util::APP_NAME), "It waits quietly in the tray.", Tone::Subtle, Ctl::Autostart, s.autostart);
            l.end_section();
        }
        Step::Done => {
            l.text("You're all set", TITLE, Tone::Text, title_gap);
            let (keys, others) = capture_keys(s);
            let how = if keys.is_empty() { "Click Prism's icon in the tray to capture.".to_string() } else { format!("Press {} to capture.", spoken(&keys)) };
            l.text(&format!("{how} {} waits in the tray: click its icon to capture too, or right-click it for Settings.", crate::util::APP_NAME), BODY, Tone::Subtle, 22.0);
            if !keys.is_empty() {
                let h = big_caps_h(s, &others);
                l.scene.big_caps = Some((keys, others, l.y));
                l.y += h + s.px(26.0);
            }
            l.row("Once you've chosen a region", "Draw on it if you like, then press Enter to copy or save it, as you chose. Esc closes without capturing.", Tone::Subtle, None, false);
            l.end_section();
        }
    }
    // The foot: Back, and the button that moves on.
    let (w, h) = (s.px(BUTTON_W), s.px(34.0));
    let y = footer_top(s) + (s.px(FOOTER_H) - h) / 2;
    let right = s.size().0 - s.px(SIDE);
    let next = match step {
        Step::Welcome => "Get started",
        Step::Import if s.import_undo.is_none() => "Skip",
        Step::Done => "Capture now",
        _ => "Next",
    };
    l.scene.controls.push(Control { ctl: Ctl::Next, rect: IRect::new(right - w, y, w, h), kind: Kind::Primary { label: next } });
    if page > 0 {
        let bw = s.px(96.0);
        l.scene.controls.push(Control { ctl: Ctl::Back, rect: IRect::new(right - w - s.px(10.0) - bw, y, bw, h), kind: Kind::Button { label: "Back", ghost: false } });
    }
    l.scene.height = l.y;
    l.scene
}

/// Goes to another page of the welcome, sliding it in from the side it comes from.
fn welcome_go(s: &mut State, page: usize) {
    let page = page.min(welcome_steps(s).len() - 1);
    let Some(w) = &mut s.welcome else { return };
    if page == w.page {
        return;
    }
    stop_recording(s);
    let Some(w) = &mut s.welcome else { return };
    w.forward = page > w.page;
    w.page = page;
    s.focus = None;
    s.hover = None;
    s.hover_row = None;
    let still = s.anims.still;
    s.anims.map.insert(Key::Page, Anim { value: if still { 1.0 } else { 0.0 }, velocity: 0.0, target: 1.0, motion: PAGE_IN });
    s.restage();
    animate(s);
}

/// How far into its opening drag the logo is, from 0 to 1.
fn logo_progress(s: &State) -> f32 {
    match &s.welcome {
        Some(w) if !s.anims.still && !s.preview => (w.opened.elapsed().as_secs_f32() * 1000.0 / LOGO_MS).min(1.0),
        _ => 1.0,
    }
}

fn draw_welcome_chrome(s: &mut State, pm: &mut PixmapMut) {
    let p = s.palette;
    let (width, height) = s.size();
    let rail = rail_w(s);
    let rail_color = p.rail;
    ui::fill_rect(pm, IRect::new(0, 0, rail, height), rail_color);
    ui::fill_rect(pm, IRect::new(rail - s.px(1.0).max(1), 0, s.px(1.0).max(1), height), p.line(0.07));

    // The logo, its selection dragged out and settling.
    let size = s.px(LOGO);
    let (lx, ly) = ((rail - size) / 2, s.px(40.0));
    let t = logo_progress(s);
    let eased = 1.0 - (1.0 - t).powi(3);
    let mut logo = render_dragged(size as u32, eased);
    logo.data_mut().chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
    pm.draw_pixmap(lx, ly, logo.as_ref(), &PixmapPaint::default(), Transform::identity(), None);

    let name_top = ly + size + s.px(20.0);
    let column = IRect::new(0, name_top, rail, s.px(30.0));
    s.draw_text_centered(pm, crate::util::APP_NAME, Font { px: 20.0, weight: 600 }, column, p.text);
    let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
    s.draw_text_centered(pm, &version, SMALL, IRect::new(0, name_top + s.px(30.0), rail, s.px(18.0)), p.muted);

    // The steps, joined by a line.
    let current = s.welcome.as_ref().map_or(0, |w| w.page);
    let (left, dot, row) = (s.px(40.0), s.px(24.0), s.px(40.0));
    let top = name_top + s.px(84.0);
    let thin = s.px(1.0).max(1);
    let steps = welcome_steps(s);
    for (i, name) in steps.iter().map(|step| step.name()).enumerate() {
        let y = top + i as i32 * row;
        let (done, here) = (i < current, i == current);
        let circle = IRect::new(left, y, dot, dot);
        let (cx, cy, d) = (circle.x as f32, circle.y as f32, dot as f32);
        if done || here {
            fill_rr(pm, cx, cy, d, d, d / 2.0, p.accent);
        } else {
            fill_rr(pm, cx, cy, d, d, d / 2.0, rail_color);
            stroke_rr(pm, cx, cy, d, d, d / 2.0, (1.5 * s.scale).max(1.0), p.line(0.16));
        }
        if done {
            let (mx, my, u) = (cx + d / 2.0, cy + d / 2.0, s.scale);
            let mut pb = PathBuilder::new();
            pb.move_to(mx - 4.5 * u, my + 0.2 * u);
            pb.line_to(mx - 1.3 * u, my + 3.3 * u);
            pb.line_to(mx + 4.6 * u, my - 3.4 * u);
            if let Some(path) = pb.finish() {
                let stroke = Stroke { width: 1.8 * u, line_cap: LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..Stroke::default() };
                pm.stroke_path(&path, &paint(p.on_accent), &stroke, Transform::identity(), None);
            }
        } else {
            s.draw_text_centered(pm, &(i + 1).to_string(), CAP, circle, if here { p.on_accent } else { p.muted });
        }
        let (font, color) = if here { (Font { px: 14.0, weight: 600 }, p.text) } else if done { (LABEL, p.secondary) } else { (LABEL, p.muted) };
        let label_y = y + (dot - s.line_h(font)) / 2;
        s.draw_text(pm, name, font, left + dot + s.px(14.0), label_y, color);
        if i + 1 < steps.len() {
            let line_top = y + dot + s.px(4.0);
            ui::fill_rect(pm, IRect::new(left + dot / 2 - thin / 2, line_top, thin, row - dot - s.px(8.0)), if done { p.accent } else { p.line(0.12) });
        }
    }

    // The foot's line, across the page.
    ui::fill_rect(pm, IRect::new(rail, footer_top(s), width - rail, thin), p.line(0.07));
    draw_captions(s, pm);
}

/// How tall the large shortcut is, with the line of others under it.
fn big_caps_h(s: &State, others: &[String]) -> i32 {
    s.px(BIG_CAP_H) + if others.is_empty() { 0 } else { s.px(14.0) + s.px(CAP_H) }
}

/// A shortcut drawn large and centred on the page, as keys, with "or" and the others that do the
/// same, small, under it.
fn draw_big_caps(s: &State, pm: &mut PixmapMut, keys: &str, others: &[String], top: i32) {
    if !others.is_empty() {
        let (or_w, or_h) = s.measure("or", SMALL);
        let gap = s.px(8.0);
        let total = or_w + gap + caps_width(s, others);
        let left = content_x(s) + (content_w(s) - total) / 2 + s.page_dx(top);
        let middle = top + s.px(BIG_CAP_H) + s.px(14.0) + s.px(CAP_H) / 2;
        s.draw_text(pm, "or", SMALL, left, middle - or_h / 2, s.palette.muted);
        draw_cap_groups(s, pm, others, left + total, middle, 1.0);
    }
    let left = content_x(s) + (content_w(s) - large_caps_width(s, keys, BIG_CAP_H)) / 2 + s.page_dx(top);
    draw_large_caps(s, pm, keys, left, top, BIG_CAP_H);
}

/// The keys of a shortcut drawn as large caps `height` tall, each with its width, their lettering,
/// and the gap between them.
fn large_caps<'a>(s: &State, keys: &'a str, height: f32) -> (Vec<(&'a str, i32)>, Font, i32) {
    let font = Font { px: (height * 0.42).round().max(14.0), weight: 600 };
    let pad = s.px(height * 0.42);
    let caps = keys.split('+').map(|k| hotkey::cap_label(k.trim())).map(|name| (name, (s.measure(name, font).0 + pad * 2).max(s.px(height)))).collect();
    (caps, font, s.px(height * 0.23))
}

fn large_caps_width(s: &State, keys: &str, height: f32) -> i32 {
    let (caps, _, gap) = large_caps(s, keys, height);
    caps.iter().map(|(_, w)| w).sum::<i32>() + gap * (caps.len() as i32 - 1)
}

/// Large key caps, with a lip along the bottom, from `x` and `top`.
fn draw_large_caps(s: &State, pm: &mut PixmapMut, keys: &str, mut x: i32, top: i32, height: f32) {
    let p = s.palette;
    let (caps, font, gap) = large_caps(s, keys, height);
    let h = s.px(height);
    let radius = s.px(height * 0.21) as f32;
    for (name, w) in caps {
        let (fx, fy, fw, fh) = (x as f32, top as f32, w as f32, h as f32);
        fill_rr(pm, fx, fy + 2.0 * s.scale, fw, fh, radius, p.ink(0.16));
        fill_rr(pm, fx, fy, fw, fh - 2.0 * s.scale, radius, over(over(p.bg, p.ink(0.07)), p.ink(0.08)));
        stroke_rr(pm, fx, fy, fw, fh, radius, s.scale.max(1.0).round(), p.line(0.09));
        s.draw_text_centered(pm, name, font, IRect::new(x, top, w, h - s.px(3.0)), p.text);
        x += w + gap;
    }
}

// Descriptions that change with the choice. Rows make room for the longest, so they keep
// their height as the choice, or the one pointed at, changes.

fn quick_desc(i: usize) -> String {
    match QUICK[i.min(QUICK.len() - 1)] {
        (_, QuickFinish::Off) => "The toolbar always opens, ready to mark up.".to_string(),
        (_, QuickFinish::Always) => "Every capture finishes the moment it's chosen, with no marking up.".to_string(),
        (key, _) => format!("Hold {key} as you let go of the mouse to finish at once, without the toolbar."),
    }
}

fn tool_desc(i: usize) -> String {
    match auto_tool_of(i) {
        None => "None: Select and move is in hand, and drawing tools wait on the toolbar.".to_string(),
        Some(tool) => format!("{}, as soon as a region is chosen. Dragging outside the region chooses a new one.", tool.label()),
    }
}

fn finish_desc(i: usize) -> &'static str {
    match FINISH_KEYS[i.min(FINISH_KEYS.len() - 1)].1 {
        FinishKey::Enter => "Esc cancels. Double-clicking the region finishes too.",
        FinishKey::Escape => "Enter does nothing, and the toolbar's close button cancels.",
        FinishKey::Both => "Either key finishes, and the toolbar's close button cancels.",
    }
}

fn enter_desc(i: usize) -> &'static str {
    match ENTER[i.min(ENTER.len() - 1)].1 {
        EnterAction::Copy => "Copy to the clipboard. Ctrl+C always copies, and Ctrl+S always saves.",
        EnterAction::Save => "Save to your folder. Ctrl+C always copies, and Ctrl+S always saves.",
        EnterAction::CopyAndSave => "Copy and save. Ctrl+C always copies, and Ctrl+S always saves.",
    }
}

fn smoothing_desc(i: usize) -> &'static str {
    match SMOOTHING[i.min(SMOOTHING.len() - 1)].1 {
        Smoothing::Off => "Draw and the highlighter follow the pointer exactly, wobbles and all.",
        Smoothing::Light => "Takes the jitter out of Draw and the highlighter, and leaves the rest as you drew it.",
        Smoothing::Medium => "Irons out the wobble of a light mouse or a trackpad in Draw and the highlighter.",
        Smoothing::Strong => "The smoothest lines. Small loops and sharp corners come out a little rounder.",
    }
}

fn toolbar_desc(i: usize) -> String {
    format!("{} If there's no room there, it moves to the other side.", TOOLBAR_PLACES[i.min(TOOLBAR_PLACES.len() - 1)].0)
}

fn where_desc(i: usize) -> String {
    format!("{}, on the screen you captured. Problems with Prism show here even with popups off.", POPUP_POSITIONS[i.min(POPUP_POSITIONS.len() - 1)].0)
}

/// What the next file will be called.
fn example_name(s: &State) -> String {
    let pattern = shown_value(s, Field::FileName);
    let pattern = if pattern.trim().is_empty() { Settings::default().file_name } else { pattern };
    format!("{}.png", naming::format_name(&pattern, crate::util::now_stamp(), 1920, 1080))
}

// --- Drawing ----------------------------------------------------------------------------------

fn paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(paint_color(c));
    p.anti_alias = true;
    p
}

fn fill_rr(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
    if c.a == 0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let whole = [x, y, w, h, r].iter().all(|v| v.fract() == 0.0);
    if whole && r > 0.0 && h > 2.0 * r + 2.0 {
        // A tall card: smoothing the edges of the whole shape costs more than everything else
        // on the page put together, yet only the rounded ends need it. On whole pixels the
        // straight middle is a plain rectangle, and the three parts meet exactly.
        let k = r * 0.552_284_8;
        let (right, bottom) = (x + w, y + h);
        let mut pb = PathBuilder::new();
        pb.move_to(x, y + r);
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
        pb.line_to(right - r, y);
        pb.cubic_to(right - r + k, y, right, y + r - k, right, y + r);
        pb.close();
        pb.move_to(x, bottom - r);
        pb.line_to(right, bottom - r);
        pb.cubic_to(right, bottom - r + k, right - r + k, bottom, right - r, bottom);
        pb.line_to(x + r, bottom);
        pb.cubic_to(x + r - k, bottom, x, bottom - r + k, x, bottom - r);
        pb.close();
        if let Some(path) = pb.finish() {
            pm.fill_path(&path, &paint(c), FillRule::Winding, Transform::identity(), None);
        }
        if let Some(middle) = tiny_skia::Rect::from_xywh(x, y + r, w, h - 2.0 * r) {
            let mut flat = paint(c);
            flat.anti_alias = false;
            pm.fill_rect(middle, &flat, Transform::identity(), None);
        }
        return;
    }
    if let Some(path) = rounded_rect(x, y, w, h, r) {
        pm.fill_path(&path, &paint(c), FillRule::Winding, Transform::identity(), None);
    }
}

// A rectangle, its corners, its line and its colour: each is one thing, and reads better
// spelled out where it's drawn than wrapped up to be passed in.
#[allow(clippy::too_many_arguments)]
fn stroke_rr(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, c: Rgba) {
    if c.a == 0 {
        return;
    }
    let half = width / 2.0;
    if let Some(path) = rounded_rect(x + half, y + half, w - width, h - width, (r - half).max(0.0)) {
        pm.stroke_path(&path, &paint(c), &Stroke { width, ..Stroke::default() }, Transform::identity(), None);
    }
}

fn rect_f(r: IRect) -> (f32, f32, f32, f32) {
    (r.x as f32, r.y as f32, r.w as f32, r.h as f32)
}

fn line(pm: &mut PixmapMut, a: (f32, f32), b: (f32, f32), width: f32, c: Rgba) {
    let mut pb = PathBuilder::new();
    pb.move_to(a.0, a.1);
    pb.line_to(b.0, b.1);
    if let Some(path) = pb.finish() {
        pm.stroke_path(&path, &paint(c), &Stroke { width, line_cap: LineCap::Round, ..Stroke::default() }, Transform::identity(), None);
    }
}

/// Lays the page out again, if something has changed what's on it.
fn stage(s: &mut State) {
    if s.scene_stale {
        s.scene = layout(s);
        s.scene_stale = false;
        s.scroll_to = s.scroll_to.clamp(0.0, s.max_scroll());
        s.scroll = s.scroll.clamp(0.0, s.max_scroll());
    }
}

fn render(s: &mut State) {
    stage(s);
    let Some(mut canvas) = s.canvas.take() else { return };
    {
        let mut pm = canvas.pixmap();
        draw(s, &mut pm);
    }
    s.canvas = Some(canvas);
    s.update_drawn = match s.control(Ctl::Update) {
        Some(c) if label_in_view(s, c) => button_part(c.ctl, &c.kind),
        Some(_) => UNSEEN,
        None => 0,
    };
}

/// Whether the label of the button `c` is wholly in view, under the header and above the
/// bottom edge: what it says can be read. A sliver of the button isn't enough, and the button
/// itself may be cut off as long as every row of the label that has ink in it is on the screen.
fn label_in_view(s: &State, c: &Control) -> bool {
    let (Kind::Button { label, .. } | Kind::Primary { label }) = &c.kind else { return false };
    let Some((top, bottom)) = label_ink(s, label, STRONG) else { return false };
    let r = s.on_screen(c.rect);
    // Placed as `draw_text_centered` places it.
    let y = r.y + (r.h - s.measure(label, STRONG).1) / 2;
    y + top >= s.header_h() && y + bottom <= s.size().1
}

/// The first row of `text`'s picture with ink in it, and the row after the last.
fn label_ink(s: &State, text: &str, font: Font) -> Option<(i32, i32)> {
    let mask = s.font.mask_weight(text, font.px * s.scale, font.weight)?;
    let inked = |row: &u32| mask.data[(*row * mask.w) as usize..((*row + 1) * mask.w) as usize].iter().any(|&a| a > 0);
    let top = (0..mask.h).find(inked)?;
    let bottom = (0..mask.h).rev().find(inked)?;
    Some((top as i32, bottom as i32 + 1))
}

fn draw(s: &mut State, pm: &mut PixmapMut) {
    let p = s.palette;
    pm.fill(paint_color(p.bg));
    let (width, height) = s.size();
    let header = s.header_h();

    // The page, under the header.
    let scene = std::mem::take(&mut s.scene);
    let visible = |r: IRect, s: &State| {
        let r = s.on_screen(r);
        r.bottom() > header && r.y < height
    };
    for heading in &scene.headings {
        let y = heading.y + s.page_dy();
        if y + s.px(30.0) > header && y < height {
            s.draw_text(pm, heading.text, HEADING, heading.x + s.page_dx(heading.y), y, p.text);
        }
    }
    if let Some((keys, others, top)) = &scene.big_caps {
        draw_big_caps(s, pm, keys, others, *top);
    }
    for row in &scene.rows {
        draw_row(s, pm, row, header, height);
    }
    for control in &scene.controls {
        if visible(control.rect, s) {
            draw_control(s, pm, control);
        }
    }
    for note in &scene.notes {
        let line_h = s.line_h(note.font);
        let dx = s.page_dx(note.y);
        for (i, text) in note.lines.iter().enumerate() {
            let y = note.y + s.page_dy() + i as i32 * line_h;
            if y + line_h > header && y < height {
                let x = if note.x < 0 { (width - s.measure(text, note.font).0) / 2 } else { note.x + dx };
                s.draw_text(pm, text, note.font, x, y, p.tone(note.tone));
            }
        }
    }
    if let Some(focus) = s.focus.filter(|_| s.focus_ring)
        && let Some(c) = scene.controls.iter().find(|c| c.ctl == focus)
        && visible(c.rect, s)
    {
        let r = s.on_screen(c.rect).inflate(s.px(3.0));
        let radius = control_radius(s, c) + s.px(3.0) as f32;
        let (x, y, w, h) = rect_f(r);
        stroke_rr(pm, x, y, w, h, radius, (2.0 * s.scale).round().max(2.0), alpha(p.accent, 0.9));
    }
    s.scene = scene;

    // A page coming in fades up from the background as it rises into place. Laying the
    // background over it costs one fill, where fading every string and shape would cost many.
    let left = s.page_left();
    if left > 0.004 && !p.high_contrast {
        let area = match &s.welcome {
            Some(_) => IRect::new(rail_w(s), 0, width - rail_w(s), footer_top(s)),
            None => IRect::new(s.px(NAV_W), header, width - s.px(NAV_W), height - header),
        };
        ui::fill_rect(pm, area, alpha(p.bg, left));
    }

    if s.welcome.is_some() {
        draw_welcome_chrome(s, pm);
    } else {
        draw_scrollbar(s, pm);
        draw_strip(s, pm);
        draw_nav(s, pm);
    }
}

fn control_radius(s: &State, c: &Control) -> f32 {
    match c.kind {
        Kind::Toggle(_) => c.rect.h as f32 / 2.0,
        Kind::Segments { .. } => s.px(RADIUS + 1.0) as f32,
        _ => s.px(RADIUS) as f32,
    }
}

fn draw_row(s: &mut State, pm: &mut PixmapMut, row: &Row, header: i32, height: i32) {
    let p = s.palette;
    let r = s.on_screen(row.rect);
    let label_x = row.label_x + s.page_dx(row.rect.y);
    if r.bottom() <= header || r.y >= height {
        return;
    }
    // A hairline over every row: under the heading for the first, between rows for the rest.
    let pad = s.px(ROW_PAD);
    let thin = s.px(1.0).max(1);
    ui::fill_rect(pm, IRect::new(r.x + pad, r.y - thin, r.w - 2 * pad, thin), p.line(0.08));
    if let Some(ctl) = row.ctl {
        let lit = s.hover_row == Some(ctl) && s.thumb_grab.is_none();
        let shown = s.anims.follow(Key::Hover(ctl), if lit { 1.0 } else { 0.0 }, HOVER);
        if shown > 0.004 {
            let inner = IRect::new(r.x, r.y + s.px(3.0), r.w, r.h - s.px(6.0));
            let (x, y, w, h) = rect_f(inner);
            fill_rr(pm, x, y, w, h, s.px(RADIUS) as f32, p.ink(0.035 * shown));
        }
    }
    let label_y = if row.desc.is_empty() { r.y + (r.h - s.line_h(LABEL)) / 2 } else { r.y + s.px(11.0) };
    if let Some(tool) = row.icon {
        let box_ = IRect::new(label_x - s.px(30.0), r.y, s.px(22.0), r.h);
        ui::icon(pm, &s.font, Btn::Tool(tool), box_, p.secondary, s.scale, IconExtra { color: p.secondary, width: 4.0 });
    }
    match &row.lead {
        Some(keys) => {
            draw_large_caps(s, pm, keys, label_x, r.y + s.px(LEAD_TOP), LEAD_CAP_H);
        }
        None => s.draw_text(pm, &row.label, LABEL, label_x, label_y, p.text),
    }
    if !row.caps.is_empty() {
        draw_cap_groups(s, pm, &row.caps, row.caps_right + (label_x - row.label_x), r.y + row.caps_dy, if row.caps_on { 1.0 } else { 0.4 });
    }
    let line_h = s.line_h(SMALL);
    for (i, text) in row.desc.iter().enumerate() {
        s.draw_text(pm, text, SMALL, label_x, r.y + desc_top(s, row.lead.is_some()) + i as i32 * line_h, p.tone(row.tone));
    }
}

/// The track of a switch that's off, `lit` as far as the pointer is over its row. A switch has
/// to be seen to be found: on white, the track is dark enough to stand out both from the page
/// and from its own white knob, three to one or better. On dark, a quiet track is enough, as
/// the bright knob shows against it.
fn switch_off(p: &Palette, lit: f32) -> Rgba {
    over(p.bg, p.ink(if p.dark { 0.16 } else { 0.44 } + 0.04 * lit))
}

/// The knob of a switch that's off.
fn switch_knob_off(p: &Palette) -> Rgba {
    if p.dark { rgb(0xE5, 0xE5, 0xE5) } else { rgb(0xFF, 0xFF, 0xFF) }
}

fn draw_control(s: &mut State, pm: &mut PixmapMut, c: &Control) {
    let p = s.palette;
    let r = s.on_screen(c.rect);
    let (x, y, w, h) = rect_f(r);
    let hovered = matches!(s.hover, Some((ctl, _)) if ctl == c.ctl);
    let pressed = matches!(s.pressed, Some((ctl, _)) if ctl == c.ctl) && hovered;
    match &c.kind {
        Kind::Toggle(on) => {
            let k = s.anims.follow(Key::Slide(c.ctl), if *on { 1.0 } else { 0.0 }, GLIDE).clamp(0.0, 1.0);
            let press = s.anims.follow(Key::Pressed(c.ctl), if pressed { 1.0 } else { 0.0 }, PRESS);
            let row_lit = s.anims.value(Key::Hover(c.ctl));
            // Off: a grey track that firms up a little under the pointer. On: the accent.
            let track = mix(switch_off(&p, row_lit), p.accent, k);
            fill_rr(pm, x, y, w, h, h / 2.0, track);
            if p.high_contrast {
                stroke_rr(pm, x, y, w, h, h / 2.0, 1.0, p.text);
            }
            let inset = 2.0 * s.scale;
            let knob_h = h - 2.0 * inset;
            // Pressing stretches the knob toward where it's going.
            let knob_w = knob_h + 3.0 * s.scale * press;
            let kx = x + inset + k * (w - 2.0 * inset - knob_w);
            fill_rr(pm, kx, y + inset, knob_w, knob_h, knob_h / 2.0, mix(switch_knob_off(&p), p.on_accent, k));
        }
        Kind::Segments { segs, selected, seg_w } => {
            let radius = control_radius(s, c);
            fill_rr(pm, x, y, w, h, radius, p.ink(if p.dark { 0.045 } else { 0.04 }));
            stroke_rr(pm, x, y, w, h, radius, s.scale.max(1.0).round(), p.line(if p.high_contrast { 1.0 } else { 0.06 }));
            let inset = s.px(SEG_INSET) as f32;
            let glide = s.anims.follow(Key::Slide(c.ctl), *selected as f32, GLIDE);
            // High contrast swaps the label colours at once, so the fill moves at once too.
            let at = if p.high_contrast { *selected as f32 } else { glide };
            let (pill_x, pill_h) = (x + inset + at * *seg_w as f32, h - 2.0 * inset);
            let pill_r = (radius - inset).max(2.0);
            // The chosen part: a raised face, lighter on dark and white on light.
            let face = if p.high_contrast { p.accent } else if p.dark { over(p.bg, p.ink(0.11)) } else { rgb(0xFF, 0xFF, 0xFF) };
            fill_rr(pm, pill_x, y + inset, *seg_w as f32, pill_h, pill_r, face);
            stroke_rr(pm, pill_x, y + inset, *seg_w as f32, pill_h, pill_r, s.scale.max(1.0).round(), p.line(if p.dark { 0.06 } else { 0.1 }));
            for (i, seg) in segs.iter().enumerate() {
                let cell = IRect::new(r.x + s.px(SEG_INSET) + i as i32 * seg_w, r.y + s.px(SEG_INSET), *seg_w, r.h - 2 * s.px(SEG_INSET));
                let lit = s.anims.follow(Key::HoverPart(c.ctl, i), if s.hover == Some((c.ctl, i)) { 1.0 } else { 0.0 }, QUICK_FADE);
                let color = if i == *selected {
                    if p.high_contrast { p.on_accent } else { p.text }
                } else {
                    mix(p.subtle, p.text, lit * 0.6)
                };
                match seg {
                    Seg::Text(label) => s.draw_text_centered(pm, label, STRONG, cell, color),
                    Seg::Icon(tool) => {
                        let icon_scale = s.scale * 0.92;
                        ui::icon(pm, &s.font, Btn::Tool(*tool), cell, color, icon_scale, IconExtra { color, width: 4.0 });
                    }
                    Seg::Swatch(swatch) => {
                        let d = 14.0 * s.scale;
                        let (cx, cy) = (cell.x as f32 + cell.w as f32 / 2.0, cell.y as f32 + cell.h as f32 / 2.0);
                        fill_rr(pm, cx - d / 2.0, cy - d / 2.0, d, d, d / 2.0, *swatch);
                        // A rim, so black shows on dark and white on light.
                        stroke_rr(pm, cx - d / 2.0, cy - d / 2.0, d, d, d / 2.0, s.scale.max(1.0), p.line(0.3));
                    }
                    Seg::Dot(width) => {
                        let d = (2.5 + width * 0.85) * s.scale;
                        let (cx, cy) = (cell.x as f32 + cell.w as f32 / 2.0, cell.y as f32 + cell.h as f32 / 2.0);
                        fill_rr(pm, cx - d / 2.0, cy - d / 2.0, d, d, d / 2.0, color);
                    }
                }
            }
        }
        Kind::Button { label, ghost } => {
            let lit = s.anims.follow(Key::Hover(c.ctl), if hovered { 1.0 } else { 0.0 }, QUICK_FADE);
            let press = s.anims.follow(Key::Pressed(c.ctl), if pressed { 1.0 } else { 0.0 }, PRESS);
            let radius = control_radius(s, c);
            let base = if *ghost { 0.0 } else { 0.05 };
            let fill = base + (0.085 - base) * lit + 0.04 * press;
            fill_rr(pm, x, y, w, h, radius, p.ink(fill));
            if !*ghost || lit > 0.0 {
                stroke_rr(pm, x, y, w, h, radius, s.scale.max(1.0).round(), p.line((0.09 + 0.03 * lit) * if *ghost { lit } else { 1.0 }));
            }
            let text = if matches!(c.ctl, Ctl::Chip(_)) { format!("+ {label}") } else { label.to_string() };
            let font = if matches!(c.ctl, Ctl::Chip(_) | Ctl::ResetToolKeys) { CAP } else { STRONG };
            // Nothing to reset: the button says so by being quiet.
            let idle = c.ctl == Ctl::ResetToolKeys && s.settings.tool_keys == ToolKeys::default();
            let color = if *ghost { mix(p.subtle, p.text, lit) } else if idle { mix(p.muted, p.subtle, lit) } else { p.text };
            s.draw_text_centered(pm, &text, font, r, color);
        }
        Kind::Primary { label } => {
            let lit = s.anims.follow(Key::Hover(c.ctl), if hovered { 1.0 } else { 0.0 }, QUICK_FADE);
            let press = s.anims.follow(Key::Pressed(c.ctl), if pressed { 1.0 } else { 0.0 }, PRESS);
            let radius = control_radius(s, c);
            // Hover and press move the fill away from its text colour, so the label only gains contrast.
            let away = if p.on_accent.r > 128 { rgb(0, 0, 0) } else { rgb(0xFF, 0xFF, 0xFF) };
            // High contrast keeps the system's own highlight pair exactly.
            let fill = if p.high_contrast { p.accent } else { mix(p.accent, away, 0.1 * lit + 0.14 * press) };
            fill_rr(pm, x, y, w, h, radius, fill);
            if p.high_contrast {
                // The colours stay exact, so the border shows hover and press: it doubles.
                let thin = s.scale.max(1.0).round();
                stroke_rr(pm, x, y, w, h, radius, if hovered || pressed { 2.0 * thin } else { thin }, p.text);
            }
            s.draw_text_centered(pm, label, STRONG, r, p.on_accent);
        }
        Kind::Dropdown { label } => {
            let lit = s.anims.follow(Key::Hover(c.ctl), if hovered { 1.0 } else { 0.0 }, QUICK_FADE);
            let radius = control_radius(s, c);
            fill_rr(pm, x, y, w, h, radius, p.ink(if pressed { 0.12 } else { 0.05 + 0.04 * lit }));
            stroke_rr(pm, x, y, w, h, radius, s.scale.max(1.0).round(), p.line(0.06 + 0.04 * lit));
            let pad = s.px(12.0);
            s.draw_text(pm, label, STRONG, r.x + pad, r.y + (r.h - s.line_h(STRONG)) / 2, p.text);
            // A chevron pointing down, at the right.
            let (cx, cy, u) = (x + w - pad as f32 - 5.0 * s.scale, y + h / 2.0, s.scale);
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 4.5 * u, cy - 2.0 * u);
            pb.line_to(cx, cy + 2.5 * u);
            pb.line_to(cx + 4.5 * u, cy - 2.0 * u);
            if let Some(path) = pb.finish() {
                let stroke = Stroke { width: 1.6 * u, line_cap: LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..Stroke::default() };
                pm.stroke_path(&path, &paint(mix(p.subtle, p.text, lit)), &stroke, Transform::identity(), None);
            }
        }
        Kind::Recorder(slot) => {
            let listening = s.recording == Some(*slot);
            let lit = s.anims.follow(Key::Hover(c.ctl), if hovered || listening { 1.0 } else { 0.0 }, QUICK_FADE);
            let radius = control_radius(s, c);
            fill_rr(pm, x, y, w, h, radius, p.ink(0.03 + 0.03 * lit));
            let border = if listening { alpha(p.accent, 0.85) } else { p.line(0.07 + 0.04 * lit) };
            stroke_rr(pm, x, y, w, h, radius, s.scale.max(1.0).round(), border);
            let pad = s.px(10.0);
            if listening {
                if s.held.is_empty() {
                    s.draw_text(pm, "Press keys\u{2026}", BODY, r.x + pad + s.px(2.0), r.y + (r.h - s.line_h(BODY)) / 2, p.accent);
                } else {
                    let held = s.held.clone();
                    draw_caps(s, pm, &held, r.x + pad - s.px(2.0), r.y + r.h / 2, 1.0);
                }
                return;
            }
            let keys = shortcut(&s.settings.hotkeys, *slot).to_string();
            if keys.trim().is_empty() {
                s.draw_text(pm, "Off", BODY, r.x + pad + s.px(2.0), r.y + (r.h - s.line_h(BODY)) / 2, p.muted);
            } else {
                draw_caps(s, pm, &keys, r.x + pad - s.px(2.0), r.y + r.h / 2, 1.0);
            }
            // "Default", or a way back to it.
            let (tag, color) = if is_default(s, *slot) {
                ("Default", p.muted)
            } else {
                let lit = s.anims.follow(Key::HoverPart(c.ctl, 1), if s.hover == Some((c.ctl, 1)) { 1.0 } else { 0.0 }, QUICK_FADE);
                ("Reset", mix(p.subtle, p.accent, lit))
            };
            let (tw, th) = s.measure(tag, SMALL);
            s.draw_text(pm, tag, SMALL, r.right() - pad - tw, r.y + (r.h - th) / 2, color);
        }
        Kind::ToolKey(i) => {
            let listening = s.tool_listening == Some(*i);
            let lit = s.anims.follow(Key::Hover(c.ctl), if hovered || listening { 1.0 } else { 0.0 }, QUICK_FADE);
            let radius = control_radius(s, c);
            fill_rr(pm, x, y, w, h, radius, p.ink(0.05 + 0.035 * lit));
            let border = if listening { alpha(p.accent, 0.9) } else { p.line(0.09 + 0.04 * lit) };
            stroke_rr(pm, x, y, w, h, radius, if listening { (1.5 * s.scale).max(1.5) } else { s.scale.max(1.0).round() }, border);
            if listening {
                s.draw_text_centered(pm, "?", STRONG, r, p.accent);
            } else {
                let letter = s.settings.tool_keys.key(Tool::ALL[*i]).to_string();
                s.draw_text_centered(pm, &letter, Font { px: 13.0, weight: 600 }, r, p.text);
            }
        }
        Kind::Field(field) => {
            let editing = s.editing == Some(*field);
            let lit = s.anims.follow(Key::Hover(c.ctl), if hovered && !editing { 1.0 } else { 0.0 }, QUICK_FADE);
            let focus = s.anims.follow(Key::Pressed(c.ctl), if editing { 1.0 } else { 0.0 }, HOVER);
            let radius = control_radius(s, c);
            // Editing, its fill matches the text box laid over it.
            fill_rr(pm, x, y, w, h, radius, if editing { edit_background(&p) } else { p.ink(0.035 + 0.025 * lit) });
            stroke_rr(pm, x, y, w, h, radius, s.scale.max(1.0).round(), mix(p.line(0.09 + 0.04 * lit), alpha(p.accent, 0.9), focus));
            // The text box draws its own text, but not in a picture of the window.
            if !editing || s.preview {
                let pad = s.px(12.0);
                let (value, hint) = match field {
                    Field::Folder => (s.settings.save_dir.clone(), crate::util::default_save_dir().display().to_string()),
                    Field::FileName => (s.settings.file_name.clone(), Settings::default().file_name),
                };
                let (text, color) = if value.is_empty() { (hint, p.muted) } else { (value, p.text) };
                let text = s.elide(&text, BODY, r.w - 2 * pad);
                s.draw_text(pm, &text, BODY, r.x + pad, r.y + (r.h - s.line_h(BODY)) / 2, color);
            }
            if *field == Field::FileName {
                // What the next file will be called, at the right of the line below.
                let example = example_name(s);
                let shown = s.elide(&example, SMALL, r.w / 2);
                let (tw, _) = s.measure(&shown, SMALL);
                let line_y = r.bottom() + s.px(10.0) + (s.px(26.0) - s.line_h(SMALL)) / 2;
                s.draw_text(pm, &shown, SMALL, r.right() - tw, line_y, p.muted);
            }
        }
        Kind::Picker(spot) => draw_picker(s, pm, c, r, *spot),
        Kind::BarPicker(spot) => draw_bar_picker(s, pm, c, r, *spot),
    }
}

/// The spots of the popup picker, in `POPUP_POSITIONS` order, inside the screen `r`.
fn picker_spots(s: &State, r: IRect) -> [IRect; 6] {
    let screen = picker_screen(s, r);
    let (cw, ch) = (screen.w / 3, screen.h / 2);
    std::array::from_fn(|i| IRect::new(screen.x + (i as i32 % 3) * cw, screen.y + (i as i32 / 3) * ch, cw, ch))
}

fn picker_screen(s: &State, r: IRect) -> IRect {
    IRect::new(r.x, r.y, r.w, r.h - s.px(10.0))
}

fn draw_picker(s: &mut State, pm: &mut PixmapMut, c: &Control, r: IRect, chosen: usize) {
    let p = s.palette;
    let screen = picker_screen(s, r);
    let (x, y, w, h) = rect_f(screen);
    let radius = s.px(7.0) as f32;
    fill_rr(pm, x, y, w, h, radius, p.ink(0.05));
    stroke_rr(pm, x, y, w, h, radius, s.scale.max(1.0).round(), p.line(0.16));
    // The stand.
    let stand_w = s.px(22.0) as f32;
    fill_rr(pm, x + (w - stand_w) / 2.0, y + h + s.px(4.0) as f32, stand_w, s.px(3.0) as f32, s.px(1.5) as f32, p.ink(0.18));
    let pad = s.px(5.0) as f32;
    let (toast_w, toast_h) = (s.px(20.0) as f32, s.px(7.0) as f32);
    for (i, spot) in picker_spots(s, r).iter().enumerate() {
        let lit = s.anims.follow(Key::HoverPart(c.ctl, i), if s.hover == Some((c.ctl, i)) { 1.0 } else { 0.0 }, QUICK_FADE);
        let col = i % 3;
        let top = i < 3;
        let tx = match col {
            0 => x + pad,
            1 => x + (w - toast_w) / 2.0,
            _ => x + w - pad - toast_w,
        };
        let ty = if top { y + pad } else { y + h - pad - toast_h };
        if i == chosen {
            fill_rr(pm, tx, ty, toast_w, toast_h, s.px(2.0) as f32, p.accent);
        } else {
            // Every spot shows the popup's shape, faint, and firmer under the pointer.
            fill_rr(pm, tx, ty, toast_w, toast_h, s.px(2.0) as f32, p.ink(0.12 + 0.22 * lit));
        }
        let _ = spot;
    }
}

/// The region drawn in the toolbar picker, inside the control `r`.
fn bar_region(s: &State, r: IRect) -> IRect {
    let (mx, my) = (s.px(17.0), s.px(13.0));
    IRect::new(r.x + mx, r.y + my, r.w - 2 * mx, r.h - 2 * my)
}

/// The toolbar picker's spots, in `TOOLBAR_PLACES` order: three above the region, one down
/// each side, three below. Each is the area that picks it.
fn bar_spots(s: &State, r: IRect) -> [IRect; 8] {
    let g = bar_region(s, r);
    let third = g.w / 3;
    let row = |y: i32, h: i32, i: i32| IRect::new(g.x + i * third, y, if i == 2 { g.w - 2 * third } else { third }, h);
    let (top, bottom) = (g.y - r.y, r.bottom() - g.bottom());
    [
        row(r.y, top, 0),
        row(r.y, top, 1),
        row(r.y, top, 2),
        IRect::new(r.x, g.y, g.x - r.x, g.h),
        IRect::new(g.right(), g.y, r.right() - g.right(), g.h),
        row(g.bottom(), bottom, 0),
        row(g.bottom(), bottom, 1),
        row(g.bottom(), bottom, 2),
    ]
}

/// A region with the toolbar drawn as a small bar at each place it can go: the chosen one in
/// the accent colour, the one under the pointer lit, the rest as dots.
fn draw_bar_picker(s: &mut State, pm: &mut PixmapMut, c: &Control, r: IRect, chosen: usize) {
    let p = s.palette;
    let g = bar_region(s, r);
    let (x, y, w, h) = rect_f(g);
    let radius = s.px(3.0) as f32;
    fill_rr(pm, x, y, w, h, radius, p.ink(0.05));
    stroke_rr(pm, x, y, w, h, radius, s.scale.max(1.0).round(), p.line(0.22));
    let (long, thick, gap) = (s.px(16.0) as f32, s.px(6.0) as f32, s.px(3.0) as f32);
    for i in 0..TOOLBAR_PLACES.len() {
        let lit = s.anims.follow(Key::HoverPart(c.ctl, i), if s.hover == Some((c.ctl, i)) { 1.0 } else { 0.0 }, QUICK_FADE);
        // The bar as the toolbar would sit: lying above or below, standing at the sides.
        let (bx, by, bw, bh) = match i {
            0 | 5 => (x, 0.0, long, thick),
            1 | 6 => (x + (w - long) / 2.0, 0.0, long, thick),
            2 | 7 => (x + w - long, 0.0, long, thick),
            3 => (x - gap - thick, y, thick, long),
            _ => (x + w + gap, y, thick, long),
        };
        let by = match i {
            0..=2 => y - gap - thick,
            5..=7 => y + h + gap,
            _ => by,
        };
        if i == chosen {
            fill_rr(pm, bx, by, bw, bh, s.px(2.0) as f32, p.accent);
        } else {
            // Every place shows the bar, faint, and firmer under the pointer.
            fill_rr(pm, bx, by, bw, bh, s.px(2.0) as f32, p.ink(0.12 + 0.22 * lit));
        }
    }
}

const CAP_H: f32 = 21.0;
const CAP_PAD: f32 = 6.0;
const CAP_GAP: f32 = 4.0;

/// How wide one key cap is.
fn cap_width(s: &State, key: &str) -> i32 {
    (s.measure(hotkey::cap_label(key), CAP).0 + s.px(CAP_PAD) * 2).max(s.px(CAP_H))
}

/// How wide the caps for a shortcut such as "Ctrl+Alt+S" are.
fn keys_width(s: &State, keys: &str) -> i32 {
    let caps: Vec<i32> = keys.split('+').map(|k| cap_width(s, k.trim())).collect();
    caps.iter().sum::<i32>() + s.px(CAP_GAP) * (caps.len() as i32 - 1).max(0)
}

/// How wide shortcuts side by side are, with "or" between them.
fn caps_width(s: &State, groups: &[String]) -> i32 {
    let or = s.measure("or", SMALL).0 + 2 * s.px(8.0);
    groups.iter().map(|g| keys_width(s, g)).sum::<i32>() + or * (groups.len() as i32 - 1).max(0)
}

/// Key caps for a shortcut such as "Ctrl+Alt+S", from `x`, centred on `middle_y`, at an opacity.
fn draw_caps(s: &State, pm: &mut PixmapMut, keys: &str, x: i32, middle_y: i32, opacity: f32) {
    let p = s.palette;
    let height = s.px(CAP_H);
    let top = middle_y - height / 2;
    let mut at = x;
    for key in keys.split('+').map(str::trim) {
        let label = hotkey::cap_label(key);
        let width = cap_width(s, key);
        let (fx, fy, fw, fh) = (at as f32, top as f32, width as f32, height as f32);
        let radius = s.px(5.0) as f32;
        // Flat: a faint face and a hairline edge, so a row of them reads as keys without
        // shouting over the row's text.
        fill_rr(pm, fx, fy, fw, fh, radius, alpha(over(p.bg, p.ink(0.07)), opacity));
        stroke_rr(pm, fx, fy, fw, fh, radius, s.scale.max(1.0).round(), alpha(p.line(0.1), opacity));
        s.draw_text_centered(pm, label, CAP, IRect::new(at, top, width, height), alpha(p.secondary, opacity));
        at += width + s.px(CAP_GAP);
    }
}

/// Shortcuts side by side with "or" between them, ending at `right`.
fn draw_cap_groups(s: &State, pm: &mut PixmapMut, groups: &[String], right: i32, middle_y: i32, opacity: f32) {
    let mut at = right - caps_width(s, groups);
    let gap = s.px(8.0);
    for (i, group) in groups.iter().enumerate() {
        if i > 0 {
            let (tw, th) = s.measure("or", SMALL);
            s.draw_text(pm, "or", SMALL, at + gap, middle_y - th / 2, alpha(s.palette.muted, opacity));
            at += tw + 2 * gap;
        }
        draw_caps(s, pm, group, at, middle_y, opacity);
        at += keys_width(s, group);
    }
}

fn draw_scrollbar(s: &mut State, pm: &mut PixmapMut) {
    let Some((thumb_y, thumb_h)) = thumb(s) else { return };
    let shown = s.anims.follow(Key::Bar, if s.near_bar || s.thumb_grab.is_some() || s.anims.value(Key::Bar) > 0.0 && bar_awake(s) { 1.0 } else { 0.0 }, SLOW_FADE);
    if shown <= 0.004 {
        return;
    }
    let p = s.palette;
    let (width, _) = s.size();
    let wide_bar = s.near_bar || s.thumb_grab.is_some();
    let bw = s.px(if wide_bar { 6.0 } else { 4.0 }) as f32;
    let x = width as f32 - s.px(5.0) as f32 - bw;
    fill_rr(pm, x, thumb_y as f32, bw, thumb_h as f32, bw / 2.0, p.ink((if wide_bar { 0.34 } else { 0.24 }) * shown));
}

thread_local! {
    static BAR_AWAKE: Cell<bool> = const { Cell::new(false) };
    static NAV_LOGO: std::cell::RefCell<Option<(i32, tiny_skia::Pixmap)>> = const { std::cell::RefCell::new(None) };
}

fn bar_awake(_s: &State) -> bool {
    BAR_AWAKE.with(|b| b.get())
}

/// Where the scroll thumb is, top and height, or None when nothing scrolls.
fn thumb(s: &State) -> Option<(i32, i32)> {
    let max = s.max_scroll();
    if max <= 0.0 {
        return None;
    }
    let (_, height) = s.size();
    let inset = s.px(8.0);
    let track_top = s.header_h() + inset;
    let track = height - track_top - inset;
    let view = s.view_h() as f32;
    let h = ((view / s.scene.height as f32) * track as f32).max(s.px(36.0) as f32) as i32;
    let y = track_top + ((s.scroll / max) * (track - h) as f32).round() as i32;
    Some((y, h))
}

/// The pages in the column on the left, top to bottom.
fn nav_rects(s: &State) -> Vec<IRect> {
    let (inset, h) = (s.px(NAV_INSET), s.px(NAV_ITEM_H));
    let top = s.px(78.0);
    (0..TABS.len()).map(|i| IRect::new(inset, top + i as i32 * (h + s.px(2.0)), s.px(NAV_W) - 2 * inset, h)).collect()
}

fn caption_rects(s: &State) -> [(Ctl, IRect); 2] {
    let (width, _) = s.size();
    let (w, h) = (s.px(CAPTION_W), s.px(CAPTION_H));
    [(Ctl::Minimize, IRect::new(width - 2 * w, 0, w, h)), (Ctl::Close, IRect::new(width - w, 0, w, h))]
}

/// The strip along the top of the page: it hides what scrolls up under it, gets a line once
/// something has, and carries "Saved", minimize and close.
fn draw_strip(s: &mut State, pm: &mut PixmapMut) {
    let p = s.palette;
    let (width, _) = s.size();
    let header = s.header_h();
    let nav = s.px(NAV_W);
    ui::fill_rect(pm, IRect::new(nav, 0, width - nav, header), p.bg);
    let divider = s.anims.follow(Key::Divider, if s.scroll > 0.5 { 1.0 } else { 0.0 }, SLOW_FADE);
    if divider > 0.004 {
        let thin = s.px(1.0).max(1);
        ui::fill_rect(pm, IRect::new(nav, header - thin, width - nav, thin), p.line(0.08 * divider));
    }
    draw_captions(s, pm);

    // "Saved": a quiet word left of the window's buttons that shows at once and fades away.
    let saved = s.anims.follow(Key::Saved, if s.saved_on { 1.0 } else { 0.0 }, SAVED_FADE);
    if let (Some((text, alert)), true) = (s.saved.clone(), saved > 0.004) {
        let (tw, th) = s.measure(&text, SMALL);
        let icon = if alert { 0 } else { s.px(16.0) };
        let x = width - 2 * s.px(CAPTION_W) - s.px(14.0) - tw - icon;
        let middle = s.px(CAPTION_H) / 2;
        let ink = alpha(if alert { p.warning } else { p.subtle }, saved);
        if !alert {
            let (cx, cy) = (x as f32 + s.px(5.0) as f32, middle as f32);
            let u = s.scale;
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 4.0 * u, cy);
            pb.line_to(cx - 1.2 * u, cy + 3.0 * u);
            pb.line_to(cx + 4.2 * u, cy - 3.2 * u);
            if let Some(path) = pb.finish() {
                let stroke = Stroke { width: 1.5 * u, line_cap: LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..Stroke::default() };
                pm.stroke_path(&path, &paint(ink), &stroke, Transform::identity(), None);
            }
        }
        s.draw_text(pm, &text, SMALL, x + icon, middle - th / 2, ink);
    }
}

/// The column on the left: Prism's mark and name, the pages, and the version at the foot. The
/// page shown has a quiet fill that glides to the next one picked.
fn draw_nav(s: &mut State, pm: &mut PixmapMut) {
    let p = s.palette;
    let (_, height) = s.size();
    let nav = s.px(NAV_W);
    let thin = s.px(1.0).max(1);
    ui::fill_rect(pm, IRect::new(0, 0, nav, height), p.rail);
    ui::fill_rect(pm, IRect::new(nav - thin, 0, thin, height), p.line(if p.dark { 0.06 } else { 0.08 }));

    let mark = s.px(22.0);
    let (mx, my) = (s.px(NAV_INSET + 10.0), s.px(30.0));
    // The mark is the same each frame: drawn once per size, then reused.
    NAV_LOGO.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.as_ref().is_none_or(|(size, _)| *size != mark) {
            let mut logo = render_dragged(mark as u32, 1.0);
            logo.data_mut().chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
            *cache = Some((mark, logo));
        }
        if let Some((_, logo)) = cache.as_ref() {
            pm.draw_pixmap(mx, my, logo.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
    });
    let name_font = Font { px: 14.0, weight: 600 };
    s.draw_text(pm, crate::util::APP_NAME, name_font, mx + mark + s.px(9.0), my + (mark - s.line_h(name_font)) / 2, p.text);

    let items = nav_rects(s);
    let step = items.get(1).map_or(0, |r| r.y - items[0].y) as f32;
    let glide = s.anims.follow(Key::Slide(Ctl::Tab), s.page as f32, GLIDE);
    // High contrast swaps the label's colour at once, so its fill moves at once too.
    let at = if p.high_contrast { s.page as f32 } else { glide };
    let first = items[0];
    let (fx, fy, fw, fh) = (first.x as f32, first.y as f32 + at * step, first.w as f32, first.h as f32);
    let radius = s.px(RADIUS) as f32;
    let chosen = if p.high_contrast { p.accent } else { p.ink(if p.dark { 0.07 } else { 0.055 }) };
    fill_rr(pm, fx, fy, fw, fh, radius, chosen);
    for (i, r) in items.iter().enumerate() {
        let lit = s.anims.follow(Key::HoverPart(Ctl::Tab, i), if s.hover == Some((Ctl::Tab, i)) && i != s.page { 1.0 } else { 0.0 }, HOVER);
        if lit > 0.004 {
            let (x, y, w, h) = rect_f(*r);
            fill_rr(pm, x, y, w, h, radius, p.ink(0.04 * lit));
        }
        let color = if i == s.page {
            if p.high_contrast { p.on_accent } else { p.text }
        } else {
            mix(p.subtle, p.text, lit * 0.7)
        };
        // One weight for every page, so a label doesn't change width as the fill arrives.
        let font = BODY;
        s.draw_text(pm, TABS[i], font, r.x + s.px(10.0), r.y + (r.h - s.line_h(font)) / 2, color);
    }
    if s.focus == Some(Ctl::Tab) && s.focus_ring {
        let r = items[s.page].inflate(s.px(2.0));
        let (x, y, w, h) = rect_f(r);
        stroke_rr(pm, x, y, w, h, radius + s.px(2.0) as f32, (2.0 * s.scale).round().max(2.0), alpha(p.accent, 0.9));
    }

    let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
    let vh = s.line_h(SMALL);
    s.draw_text(pm, &version, SMALL, s.px(NAV_INSET + 10.0), height - s.px(20.0) - vh, p.muted);
}

/// Shows another page, where it was last scrolled to, rising and fading in.
fn go_page(s: &mut State, page: usize) {
    let page = page.min(TABS.len() - 1);
    if page == s.page {
        return;
    }
    // Whatever was half done on the page being left is finished first.
    stop_recording(s);
    if s.tool_listening.is_some() {
        stop_tool_listening(s);
        s.tool_note = None;
    }
    if s.editing.is_some() {
        end_edit(s, true);
    }
    s.page_scroll[s.page] = s.scroll_to;
    s.page = page;
    s.hover = None;
    s.hover_row = None;
    if s.focus != Some(Ctl::Tab) {
        s.focus = None;
    }
    // Only the layout: the frame that shows it comes with the page's fade.
    s.scene = layout(s);
    s.scene_stale = false;
    s.scroll_to = s.page_scroll[page].clamp(0.0, s.max_scroll());
    s.scroll = s.scroll_to;
    let still = s.anims.still;
    s.anims.map.insert(Key::Page, Anim { value: if still { 1.0 } else { 0.0 }, velocity: 0.0, target: 1.0, motion: PAGE_IN });
    // Rows on the new page start unlit, not fading out from the last page's hover.
    s.anims.map.retain(|k, _| !matches!(k, Key::Hover(_) | Key::HoverPart(..)) || matches!(k, Key::HoverPart(Ctl::Tab, _)));
    place_edit(s);
    animate(s);
}

/// Minimize and close, at the top right.
fn draw_captions(s: &mut State, pm: &mut PixmapMut) {
    let p = s.palette;
    for (ctl, r) in caption_rects(s) {
        let lit = s.anims.follow(Key::Hover(ctl), if s.hover.map(|h| h.0) == Some(ctl) { 1.0 } else { 0.0 }, QUICK_FADE);
        let close = ctl == Ctl::Close;
        let pressed = s.pressed.map(|h| h.0) == Some(ctl) && lit > 0.5;
        if lit > 0.0 {
            let fill = if close { alpha(rgb(0xE8, 0x11, 0x23), lit * if pressed { 0.8 } else { 1.0 }) } else { p.ink(if pressed { 0.12 } else { 0.08 } * lit) };
            ui::fill_rect(pm, r, fill);
        }
        let ink = if close { mix(p.text, rgb(0xFF, 0xFF, 0xFF), lit) } else { p.text };
        let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
        let half = 5.0 * s.scale;
        let stroke = s.scale.max(1.0);
        if close {
            line(pm, (cx - half, cy - half), (cx + half, cy + half), stroke, ink);
            line(pm, (cx - half, cy + half), (cx + half, cy - half), stroke, ink);
        } else {
            line(pm, (cx - half, cy), (cx + half, cy), stroke, ink);
        }
    }
}

// --- Hit testing ------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    /// Somewhere the window can be dragged from.
    Caption,
    Control(Ctl, usize),
    Row(Ctl),
    Thumb,
    Track,
}

fn hit(s: &State, x: i32, y: i32) -> Hit {
    for (ctl, r) in caption_rects(s) {
        if r.contains(x, y) {
            return Hit::Control(ctl, 0);
        }
    }
    let header = s.header_h();
    if s.welcome.is_none() {
        if x < s.px(NAV_W) {
            return match nav_rects(s).iter().position(|r| r.contains(x, y)) {
                Some(i) => Hit::Control(Ctl::Tab, i),
                // The rest of the column moves the window.
                None => Hit::Caption,
            };
        }
        if y < header {
            return Hit::Caption;
        }
    }
    let (width, _) = s.size();
    if x >= width - s.px(14.0)
        && let Some((ty, th)) = thumb(s)
    {
        return if (ty..ty + th).contains(&y) { Hit::Thumb } else { Hit::Track };
    }
    for c in s.scene.controls.iter().rev() {
        let r = s.on_screen(c.rect);
        let r = if matches!(c.kind, Kind::Toggle(_)) { r.inflate(s.px(4.0)) } else { r };
        if !r.contains(x, y) {
            continue;
        }
        let part = match &c.kind {
            Kind::Segments { segs, seg_w, .. } => (((x - r.x - s.px(SEG_INSET)).max(0)) / seg_w).min(segs.len() as i32 - 1) as usize,
            Kind::Picker(_) => match picker_spots(s, s.on_screen(c.rect)).iter().position(|spot| spot.contains(x, y)) {
                Some(i) => i,
                None => continue,
            },
            Kind::BarPicker(_) => match bar_spots(s, s.on_screen(c.rect)).iter().position(|spot| spot.contains(x, y)) {
                Some(i) => i,
                None => continue,
            },
            // The "Reset" at the end of a changed shortcut.
            Kind::Recorder(slot) if s.recording != Some(*slot) && !is_default(s, *slot) => {
                let zone = s.measure("Reset", SMALL).0 + s.px(24.0);
                usize::from(x >= r.right() - zone)
            }
            // "Install now" is another button than the one in its place before it. A press
            // only counts where it comes up on the part it went down on, so one held while
            // the button changed isn't a click on the new one. And it's of the button that
            // was drawn, which is the one that was seen.
            _ if c.ctl == Ctl::Update => s.update_drawn,
            _ => 0,
        };
        return Hit::Control(c.ctl, part);
    }
    for row in &s.scene.rows {
        if s.on_screen(row.rect).contains(x, y)
            && let Some(ctl) = row.ctl
        {
            return Hit::Row(ctl);
        }
    }
    // The welcome moves by its rail and the strip along its top.
    if s.welcome.is_some() && (x < rail_w(s) || y < s.px(PAGE_TOP) - s.px(8.0)) {
        return Hit::Caption;
    }
    Hit::None
}

// --- Acting -----------------------------------------------------------------------------------

/// Makes a change, saves it and puts it into effect, and says so in the header.
fn commit(s: &mut State, change: impl Fn(&mut Settings)) -> Applied {
    change(&mut s.settings);
    s.restage();
    if s.preview {
        return Applied { saved: Saved::Yes, ..Applied::default() };
    }
    let applied = app::update_settings(&change);
    // The file may have been read again on the way, with more in it that's new than this change.
    if let Some(now) = app::settings_snapshot() {
        take_settings(s, now);
    }
    // The change is in effect either way. What's said is whether it will still be there next time.
    match applied.saved {
        Saved::Yes => show_saved(s, "Saved", false),
        Saved::FileHasError => show_saved(s, NOT_SAVED_FILE_ERROR, true),
        Saved::CouldNotRead => show_saved(s, NOT_SAVED_NO_READ, true),
        Saved::CouldNotWrite => show_saved(s, NOT_SAVED_NO_WRITE, true),
    }
    applied
}

const NOT_SAVED_FILE_ERROR: &str = "Not saved: the settings file has an error";
const NOT_SAVED_NO_READ: &str = "Not saved: couldn't read the settings file";
const NOT_SAVED_NO_WRITE: &str = "Not saved: couldn't write the settings file";
const NOT_CHANGED_AUTOSTART: &str = "Not changed: Windows wouldn't allow it";

fn show_saved(s: &mut State, text: &str, alert: bool) {
    s.saved = Some((text.to_string(), alert));
    s.saved_on = true;
    if !s.hwnd.is_invalid() {
        unsafe {
            SetTimer(Some(s.hwnd), SAVED_TIMER, if alert { SAVED_MS * 3 } else { SAVED_MS }, None);
        }
        if !s.preview {
            // It shows for a moment in the corner, which a screen reader wouldn't come across.
            crate::a11y::announce(s.hwnd, text);
        }
    }
    animate(s);
}

/// Starts the frame timer, if it isn't running.
fn animate(s: &mut State) {
    if !s.hwnd.is_invalid() && !s.preview {
        unsafe {
            SetTimer(Some(s.hwnd), ANIM_TIMER, FRAME_MS, None);
        }
    }
    s.invalidate();
}

fn scroll_by(s: &mut State, delta: f32) {
    scroll_toward(s, s.scroll_to + delta);
}

fn scroll_toward(s: &mut State, to: f32) {
    s.scroll_to = to.clamp(0.0, s.max_scroll()).round();
    if s.anims.still {
        s.scroll = s.scroll_to;
    }
    wake_bar(s);
    animate(s);
}

fn wake_bar(s: &mut State) {
    BAR_AWAKE.with(|b| b.set(true));
    s.anims.follow(Key::Bar, 1.0, SLOW_FADE);
    if !s.hwnd.is_invalid() {
        unsafe {
            SetTimer(Some(s.hwnd), BAR_TIMER, BAR_IDLE_MS, None);
        }
    }
}

/// Scrolls so `r` (page coordinates) is in view.
fn reveal(s: &mut State, r: IRect) {
    let margin = s.px(24.0) as f32;
    let view = s.view_h() as f32;
    let (top, bottom) = (r.y as f32 - margin, r.bottom() as f32 + margin);
    if top < s.scroll_to {
        scroll_toward(s, top);
    } else if bottom > s.scroll_to + view {
        scroll_toward(s, bottom - view);
    }
}

fn activate(s: &mut State, ctl: Ctl, part: usize) {
    match ctl {
        Ctl::Tab => go_page(s, part),
        Ctl::Minimize => unsafe {
            let _ = ShowWindow(s.hwnd, SW_MINIMIZE);
        },
        Ctl::Close => unsafe {
            let _ = PostMessageW(Some(s.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        Ctl::Back => {
            let page = s.welcome.as_ref().map_or(0, |w| w.page);
            welcome_go(s, page.saturating_sub(1));
        }
        Ctl::Next => {
            let page = s.welcome.as_ref().map_or(0, |w| w.page);
            if page + 1 < welcome_steps(s).len() {
                welcome_go(s, page + 1);
            } else {
                if let Some(w) = &mut s.welcome {
                    w.capture_after = true;
                }
                unsafe {
                    let _ = PostMessageW(Some(s.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        Ctl::Autostart => {
            if s.preview {
                s.autostart = !s.autostart;
            } else {
                let wanted = !s.autostart;
                crate::system::set_autostart(wanted);
                // Shows what really happened, in case the registry said no.
                s.autostart = crate::system::autostart_enabled();
                if s.autostart == wanted {
                    show_saved(s, "Saved", false);
                } else {
                    show_saved(s, NOT_CHANGED_AUTOSTART, true);
                }
            }
            s.restage();
        }
        Ctl::TakeKey(key) => {
            let on = !s.settings.takes(key);
            let clash = (0..SHORTCUTS.len()).find(|slot| hotkey::same(shortcut(&s.settings.hotkeys, *slot), key.keys()));
            if let Some(slot) = clash.filter(|_| on) {
                // Two shortcuts can't share a key. The one that has it says so, to be changed first.
                s.slot_notes[slot] = Some(format!("This already uses {}. Change it first, then turn that switch on.", spoken(key.keys())));
                s.restage();
                return;
            }
            let applied = commit(s, |settings| settings.set_takes(key, on));
            note_key_trouble(s, &applied);
            s.restage();
        }
        Ctl::Recorder(slot) if part == 1 => {
            stop_recording(s);
            use_shortcut(s, slot, default_shortcut(slot));
        }
        Ctl::Recorder(slot) => start_recording(s, slot),
        Ctl::ToolKey(i) => start_tool_listening(s, i),
        Ctl::ResetToolKeys => {
            stop_tool_listening(s);
            s.tool_note = None;
            if s.settings.tool_keys != ToolKeys::default() {
                commit(s, |settings| settings.tool_keys = ToolKeys::default());
            }
            s.restage();
        }
        Ctl::LiveCapture => {
            let on = !s.settings.live_capture;
            commit(s, |settings| settings.live_capture = on);
        }
        Ctl::Magnifier => {
            let on = !s.settings.magnifier;
            commit(s, |settings| settings.magnifier = on);
        }
        Ctl::Cursor => {
            let on = !s.settings.capture_cursor;
            commit(s, |settings| settings.capture_cursor = on);
        }
        Ctl::SaveCopies => {
            let on = !s.settings.save_copies;
            commit(s, |settings| settings.save_copies = on);
        }
        Ctl::WinSearch => {
            let on = !s.settings.win_s_search;
            commit(s, |settings| settings.win_s_search = on);
        }
        Ctl::Notify => {
            let on = !s.settings.notify;
            commit(s, |settings| settings.notify = on);
        }
        Ctl::Accent => {
            use prism_core::settings::Accent;
            let accent = if part == 0 { Accent::Windows } else { Accent::Violet };
            if accent != s.settings.accent {
                commit(s, |settings| settings.accent = accent);
                s.palette = s.palette.with_accent(accent);
            }
        }
        Ctl::CheckUpdates => {
            let on = !s.settings.check_updates;
            commit(s, |settings| settings.check_updates = on);
        }
        Ctl::Update => match update_press(part, &update_phase(s)) {
            // Dropped, and the page catches up.
            UpdatePress::Stale => s.restage(),
            _ if s.preview => {}
            UpdatePress::Install => crate::update::install(),
            UpdatePress::Look => crate::update::check_now(),
            UpdatePress::OpenPage => crate::update::open_page(),
            UpdatePress::Nothing => {}
        },
        Ctl::QuickFinish => {
            let quick = QUICK[part.min(QUICK.len() - 1)].1;
            if quick != s.settings.quick_finish {
                commit(s, |settings| settings.quick_finish = quick);
            }
        }
        Ctl::StartColor => {
            let color = part.checked_sub(1).and_then(|i| color_choices(&s.settings).get(i).copied());
            if color != s.settings.start_color {
                commit(s, |settings| settings.start_color = color);
            }
        }
        Ctl::StartWidth => {
            let width = part.checked_sub(1).and_then(|i| width_choices(&s.settings).get(i).copied());
            if width != s.settings.start_width {
                commit(s, |settings| settings.start_width = width);
            }
        }
        Ctl::AutoTool => {
            let tool = auto_tool_of(part);
            if tool != s.settings.auto_tool {
                commit(s, |settings| settings.auto_tool = tool);
            }
        }
        Ctl::Smoothing => {
            let smoothing = SMOOTHING[part.min(SMOOTHING.len() - 1)].1;
            if smoothing != s.settings.smoothing {
                commit(s, |settings| settings.smoothing = smoothing);
            }
        }
        Ctl::FinishKey => {
            let key = FINISH_KEYS[part.min(FINISH_KEYS.len() - 1)].1;
            if key != s.settings.finish_key {
                commit(s, |settings| settings.finish_key = key);
            }
        }
        Ctl::EnterAction => {
            let action = ENTER[part.min(ENTER.len() - 1)].1;
            if action != s.settings.enter_action {
                commit(s, |settings| settings.enter_action = action);
            }
        }
        Ctl::ToolbarPlace => {
            let place = TOOLBAR_PLACES[part.min(TOOLBAR_PLACES.len() - 1)].1;
            if place != s.settings.toolbar_place {
                commit(s, |settings| settings.toolbar_place = place);
            }
        }
        Ctl::PopupPosition => {
            let place = POPUP_POSITIONS[part.min(POPUP_POSITIONS.len() - 1)].1;
            if place != s.settings.popup_position {
                commit(s, |settings| settings.popup_position = place);
                if !s.preview {
                    // Shows where they'll appear now.
                    crate::toast::show("Popups appear here", "Like this one, after you copy or save.", None, None, crate::toast::Click::None);
                }
            }
        }
        Ctl::Folder => begin_edit(s, Field::Folder, None),
        Ctl::FileName => begin_edit(s, Field::FileName, None),
        Ctl::Browse => {
            commit_text(s);
            let start = if s.preview { crate::util::default_save_dir() } else { app::current_save_dir() };
            if let Some(dir) = crate::system::pick_folder(s.hwnd, &start) {
                let dir = dir.display().to_string();
                commit(s, |settings| settings.save_dir = dir.clone());
            }
        }
        Ctl::ImportFrom => pick_import(s),
        Ctl::Import => import_or_undo(s),
        Ctl::Report => {
            let form = prism_core::report::form_url(env!("CARGO_PKG_VERSION"), &crate::system::windows_name());
            crate::util::shell_open(std::path::Path::new(&form));
        }
        Ctl::OpenFolder => {
            commit_text(s);
            let dir = app::current_save_dir();
            let _ = std::fs::create_dir_all(&dir);
            crate::util::shell_open(&dir);
        }
        Ctl::Chip(i) => {
            let placeholder = CHIPS[i.min(CHIPS.len() - 1)].1;
            if s.editing != Some(Field::FileName) {
                begin_edit(s, Field::FileName, None);
                unsafe {
                    SendMessageW(s.edit, EM_SETSEL, Some(WPARAM(usize::MAX >> 1)), Some(LPARAM(-1)));
                }
            }
            let text = wide(placeholder);
            unsafe {
                SendMessageW(s.edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(text.as_ptr() as isize)));
            }
        }
    }
}

// --- Text boxes -------------------------------------------------------------------------------

fn field_value(s: &State, field: Field) -> String {
    match field {
        Field::Folder => s.settings.save_dir.clone(),
        Field::FileName => s.settings.file_name.clone(),
    }
}

/// What a field shows: what's being typed in it, or else its setting.
fn shown_value(s: &State, field: Field) -> String {
    if s.editing == Some(field) { edit_text(s.edit) } else { field_value(s, field) }
}

fn field_ctl(field: Field) -> Ctl {
    match field {
        Field::Folder => Ctl::Folder,
        Field::FileName => Ctl::FileName,
    }
}

fn edit_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buffer = vec![0u16; len + 1];
        let copied = GetWindowTextW(edit, &mut buffer).max(0) as usize;
        String::from_utf16_lossy(&buffer[..copied])
    }
}

/// Opens a text box over a field, with the caret where it was clicked or everything selected.
fn begin_edit(s: &mut State, field: Field, click_x: Option<i32>) {
    if s.editing == Some(field) {
        return;
    }
    end_edit(s, true);
    stop_recording(s);
    stop_tool_listening(s);
    let Some(rect) = s.control(field_ctl(field)).map(|c| c.rect) else { return };
    reveal(s, rect);
    s.scroll = s.scroll_to;
    s.editing = Some(field);
    s.focus = Some(field_ctl(field));
    let value = wide(&field_value(s, field));
    let hint = wide(&match field {
        Field::Folder => crate::util::default_save_dir().display().to_string(),
        Field::FileName => Settings::default().file_name,
    });
    unsafe {
        let _ = SetWindowTextW(s.edit, PCWSTR(value.as_ptr()));
        SendMessageW(s.edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(hint.as_ptr() as isize)));
    }
    place_edit(s);
    unsafe {
        let _ = ShowWindow(s.edit, SW_SHOW);
        let _ = SetFocus(Some(s.edit));
        match click_x {
            Some(x) => {
                let mut client = RECT::default();
                let _ = GetWindowRect(s.edit, &mut client);
                let mut origin = POINT { x: client.left, y: client.top };
                let _ = ScreenToClient(s.hwnd, &mut origin);
                let local = (x - origin.x).max(0) as u32;
                let found = SendMessageW(s.edit, EM_CHARFROMPOS, None, Some(LPARAM((local | (2 << 16)) as isize))).0 as u32 & 0xFFFF;
                SendMessageW(s.edit, EM_SETSEL, Some(WPARAM(found as usize)), Some(LPARAM(found as isize)));
            }
            None => {
                SendMessageW(s.edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
        }
    }
    s.invalidate();
}

/// Puts the text box over its field, or ends the edit if the field has scrolled out of view.
fn place_edit(s: &mut State) {
    let Some(field) = s.editing else { return };
    let Some(rect) = s.control(field_ctl(field)).map(|c| s.on_screen(c.rect)) else { return };
    let (_, height) = s.size();
    if rect.y < s.header_h() || rect.bottom() > height {
        end_edit(s, true);
        return;
    }
    let pad = s.px(12.0);
    let line = s.line_h(BODY) + s.px(2.0);
    unsafe {
        let _ = SetWindowPos(s.edit, None, rect.x + pad, rect.y + (rect.h - line) / 2, rect.w - 2 * pad, line, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Closes the text box, saving what was typed unless `keep` is false.
fn end_edit(s: &mut State, keep: bool) {
    let Some(field) = s.editing else { return };
    if keep {
        commit_text(s);
    }
    s.editing = None;
    unsafe {
        let _ = KillTimer(Some(s.hwnd), TEXT_TIMER);
        let _ = ShowWindow(s.edit, SW_HIDE);
        if GetFocus() == s.edit {
            let _ = SetFocus(Some(s.hwnd));
        }
    }
    s.focus = Some(field_ctl(field));
    s.restage();
}

/// Saves the text box as typed, if it changed.
fn commit_text(s: &mut State) {
    let Some(field) = s.editing else { return };
    unsafe {
        let _ = KillTimer(Some(s.hwnd), TEXT_TIMER);
    }
    let typed = edit_text(s.edit);
    set_field(s, field, typed);
}

/// Saves `text` as a field's setting, if it's a change.
fn set_field(s: &mut State, field: Field, text: String) {
    match field {
        Field::Folder => {
            let text = text.trim().to_string();
            if text != s.settings.save_dir {
                commit(s, |settings| settings.save_dir = text.clone());
            }
        }
        Field::FileName => {
            // Left empty it means the usual name, as the hint in the box says.
            let text = if text.trim().is_empty() { Settings::default().file_name } else { text };
            if text != s.settings.file_name {
                commit(s, |settings| settings.file_name = text.clone());
            }
        }
    }
}

// --- Recording shortcuts ----------------------------------------------------------------------

fn is_repeat(lparam: LPARAM) -> bool {
    lparam.0 & (1 << 30) != 0
}

fn held_now() -> Held {
    let down = |key: u16| unsafe { GetKeyState(key as i32) } < 0;
    Held { ctrl: down(VK_CONTROL.0), alt: down(VK_MENU.0), shift: down(VK_SHIFT.0), win: down(VK_LWIN.0) || down(VK_RWIN.0) }
}

fn held_text(held: Held) -> String {
    [(held.ctrl, "Ctrl"), (held.alt, "Alt"), (held.shift, "Shift"), (held.win, "Win")].iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect::<Vec<_>>().join("+")
}

fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn note_held(s: &mut State) {
    let held = held_text(held_now());
    if held != s.held {
        s.held = held;
        s.invalidate();
    }
}

fn start_recording(s: &mut State, slot: usize) {
    if s.recording == Some(slot) {
        return;
    }
    end_edit(s, true);
    stop_tool_listening(s);
    stop_recording(s);
    s.recording = Some(slot);
    s.slot_notes[slot] = None;
    s.held.clear();
    s.focus = Some(Ctl::Recorder(slot));
    if !s.preview {
        app::pause_shortcuts(true);
    }
    s.restage();
}

fn stop_recording(s: &mut State) {
    if s.recording.take().is_none() {
        return;
    }
    s.held.clear();
    if !s.preview {
        app::pause_shortcuts(false);
    }
    s.restage();
}

/// Keys pressed while a shortcut field was listening.
fn keys_pressed(s: &mut State, slot: usize, vk: u16) {
    let held = held_now();
    let plain = held == Held::default();
    if vk == VK_ESCAPE.0 && plain {
        stop_recording(s);
        s.swallow_keys = true;
    } else if vk == VK_BACK.0 && plain {
        use_shortcut(s, slot, default_shortcut(slot));
    } else if vk == VK_DELETE.0 && plain {
        use_shortcut(s, slot, String::new());
    } else if is_modifier(vk) {
        note_held(s);
    } else {
        match hotkey::recorded(held, vk as u32) {
            Ok(text) => use_shortcut(s, slot, text),
            Err(problem) => {
                // Still listening, for another try.
                s.slot_notes[slot] = Some(problem);
                stop_recording_quietly(s, slot);
            }
        }
    }
}

/// Shows a problem under a shortcut while it keeps listening.
fn stop_recording_quietly(s: &mut State, slot: usize) {
    // The row shows the listening note while recording, so the problem would be hidden: stop
    // listening, and show it.
    if s.recording == Some(slot) {
        stop_recording(s);
        s.swallow_keys = true;
    }
    s.restage();
}

/// Puts a recorded shortcut into effect, or says why it can't be used. One taken by another app
/// leaves the old one working.
fn use_shortcut(s: &mut State, slot: usize, text: String) {
    // On its own, Print Screen captures a region or nothing: it has a switch for that, which also
    // tells Windows to let go of it.
    let taken = if prism_core::settings::is_print_screen(&text) && (slot == 0 || s.settings.take_print_screen) {
        Some(if slot == 0 { "Print Screen has a switch of its own, just above. Click to try another." } else { "Print Screen already opens Prism. Click to try another." })
    } else {
        (s.settings.take_win_shift_s && hotkey::same(&text, WindowsKey::WinShiftS.keys())).then_some("Win+Shift+S already opens Prism. Click to try another.")
    };
    if let Some(taken) = taken {
        s.slot_notes[slot] = Some(taken.into());
        stop_recording_quietly(s, slot);
        return;
    }
    if !text.is_empty() {
        let clash =(0..SHORTCUTS.len()).find(|other| *other != slot && hotkey::same(shortcut(&s.settings.hotkeys, *other), &text));
        if let Some(other) = clash {
            s.slot_notes[slot] = Some(format!("{text} is already set for \u{201C}{}\u{201D}. Click to try another.", SHORTCUTS[other].0));
            stop_recording_quietly(s, slot);
            return;
        }
    }
    let old = shortcut(&s.settings.hotkeys, slot).to_string();
    stop_recording(s);
    s.swallow_keys = true;
    if old != text {
        let applied = commit(s, |settings| set_shortcut(&mut settings.hotkeys, slot, &text));
        if let Some((_, problem)) = applied.hotkey_problems.iter().find(|(at, _)| *at == slot) {
            let problem = problem.clone();
            commit(s, |settings| set_shortcut(&mut settings.hotkeys, slot, &old));
            let kept = if old.is_empty() { "nothing changed".to_string() } else { format!("{old} still works") };
            s.slot_notes[slot] = Some(format!("{problem}, so {kept}. Click to try another."));
        }
    }
    s.restage();
}

/// Whether a message belongs to the keys that just finished a recording: what they'd type, their
/// repeats and their release. Otherwise Alt+letter beeps and Alt alone opens the window menu.
fn swallow_after_recording(s: &mut State, message: u32, lparam: LPARAM) -> bool {
    match message {
        WM_CHAR | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR => true,
        WM_KEYDOWN | WM_SYSKEYDOWN if is_repeat(lparam) => true,
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            s.swallow_keys = false;
            false
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if held_now() == Held::default() {
                s.swallow_keys = false;
            }
            true
        }
        _ => false,
    }
}

fn start_tool_listening(s: &mut State, i: usize) {
    end_edit(s, true);
    stop_recording(s);
    s.tool_listening = Some(i);
    s.tool_note = None;
    s.focus = Some(Ctl::ToolKey(i));
    s.restage();
}

fn stop_tool_listening(s: &mut State) {
    if s.tool_listening.take().is_some() {
        s.restage();
    }
}

fn tool_key_pressed(s: &mut State, i: usize, vk: u16) {
    let tool = Tool::ALL[i];
    let held = held_now();
    if vk == VK_ESCAPE.0 {
        stop_tool_listening(s);
        s.swallow_keys = true;
        return;
    }
    if is_modifier(vk) {
        return;
    }
    let letter = if vk == VK_BACK.0 { Some(tool.default_key()) } else { char::from_u32(vk as u32).filter(|c| c.is_ascii_uppercase()) };
    match letter {
        Some(letter) if !held.ctrl && !held.alt && !held.win && ToolKeys::usable(letter) => {
            stop_tool_listening(s);
            s.swallow_keys = true;
            if letter != s.settings.tool_keys.key(tool) {
                commit(s, |settings| {
                    settings.tool_keys.set(tool, letter);
                });
            }
        }
        Some(letter) if ToolKeys::usable(letter) => {
            s.tool_note = Some("Just the letter, without Ctrl, Alt or Win.".to_string());
            s.restage();
        }
        Some(letter) => {
            s.tool_note = Some(format!("{letter} is kept for something else: C copies the colour, F takes the whole screen and O copies text. Try another."));
            s.restage();
        }
        None => {
            s.tool_note = Some("Tools take a letter from A to Z. Try another.".to_string());
            s.restage();
        }
    }
}

// --- For screen readers -----------------------------------------------------------------------
//
// The window draws its own controls, so it says what they are (see `a11y`). Everything on the
// page becomes a node with a name, a role and a place on the screen. The nodes that can be
// acted on remember which control, and which part of it, they stand for, so a screen reader
// pressing one does exactly what a click there does.

/// The holder of the page tabs.
const NODE_TABS: i32 = 1;
/// The capture keys the welcome shows large.
const NODE_BIG_KEYS: i32 = 2;
/// Where the welcome is up to.
const NODE_STEP: i32 = 3;
const NODE_HEADING: i32 = 100;
const NODE_NOTE: i32 = 200;
const NODE_ROW: i32 = 400;
const NODE_CONTROL: i32 = 1000;
/// Ids set aside for each control: one for each of its parts, and the last for the group that
/// holds them.
const NODE_PARTS: i32 = 32;

/// A number for each control, the same every time, so a control keeps its id however the page
/// around it changes.
fn ctl_number(ctl: Ctl) -> i32 {
    match ctl {
        Ctl::Tab => 0,
        Ctl::Minimize => 1,
        Ctl::Close => 2,
        Ctl::Back => 3,
        Ctl::Next => 4,
        Ctl::Autostart => 5,
        Ctl::Accent => 6,
        Ctl::CheckUpdates => 7,
        Ctl::Update => 8,
        Ctl::TakeKey(WindowsKey::WinShiftS) => 9,
        Ctl::TakeKey(WindowsKey::PrintScreen) => 32,
        Ctl::WinSearch => 10,
        Ctl::ResetToolKeys => 11,
        Ctl::LiveCapture => 12,
        Ctl::Magnifier => 13,
        Ctl::Cursor => 14,
        Ctl::QuickFinish => 15,
        Ctl::AutoTool => 16,
        Ctl::StartColor => 17,
        Ctl::StartWidth => 18,
        Ctl::Smoothing => 19,
        Ctl::FinishKey => 20,
        Ctl::EnterAction => 21,
        Ctl::SaveCopies => 22,
        Ctl::Notify => 23,
        Ctl::PopupPosition => 24,
        Ctl::ToolbarPlace => 25,
        Ctl::Folder => 26,
        Ctl::Browse => 27,
        Ctl::OpenFolder => 28,
        Ctl::FileName => 29,
        Ctl::ImportFrom => 30,
        Ctl::Import => 31,
        Ctl::Report => 33,
        Ctl::Recorder(slot) => 40 + slot.min(9) as i32,
        Ctl::Chip(i) => 50 + i.min(9) as i32,
        Ctl::ToolKey(i) => 60 + i.min(39) as i32,
    }
}

fn node_id(ctl: Ctl, part: usize) -> i32 {
    NODE_CONTROL + ctl_number(ctl) * NODE_PARTS + (part as i32).min(NODE_PARTS - 2)
}

fn group_id(ctl: Ctl) -> i32 {
    NODE_CONTROL + ctl_number(ctl) * NODE_PARTS + NODE_PARTS - 1
}

/// Which part of its control a button is. Nearly always the only one. The update button is
/// the exception: it looks for a new version, and once one has come down it installs it
/// instead, which closes Prism. Those are two different things to ask for, so they are two
/// different parts, and to a screen reader two different nodes. A request made of the first
/// is then never taken for the second (see [`update_press`]), whether it came from a screen
/// reader, a click or the keyboard.
fn button_part(ctl: Ctl, kind: &Kind) -> usize {
    usize::from(ctl == Ctl::Update && matches!(kind, Kind::Primary { .. }))
}

/// What the window is showing, as it's being put together for a screen reader.
#[derive(Default)]
struct Spoken {
    nodes: Vec<crate::a11y::Node>,
    /// The control, and the part of it, that each node which can be acted on stands for.
    acts: Vec<(i32, Ctl, usize)>,
}

impl Spoken {
    fn say(&mut self, node: crate::a11y::Node) {
        self.nodes.push(node);
    }

    fn act(&mut self, node: crate::a11y::Node, ctl: Ctl, part: usize) {
        self.acts.push((node.id, ctl, part));
        self.nodes.push(node);
    }

    fn extend(&mut self, other: Spoken) {
        self.nodes.extend(other.nodes);
        self.acts.extend(other.acts);
    }
}

/// Where things in the window are on the screen.
struct Placing<'a> {
    s: &'a State,
    /// The window's top left corner, on the screen.
    origin: (i32, i32),
}

impl Placing<'_> {
    /// Something in the window, such as the tabs, which stays put.
    fn fixed(&self, r: IRect) -> IRect {
        r.offset(self.origin.0, self.origin.1)
    }

    /// Something on the page, which scrolls: where it is, and whether it's out of view.
    fn page(&self, r: IRect) -> (IRect, bool) {
        let r = self.s.on_screen(r);
        (self.fixed(r), r.bottom() <= self.s.header_h() || r.y >= self.s.size().1)
    }
}

/// A shortcut as it's said, or "off" when there isn't one.
fn spoken_keys(keys: &str) -> String {
    if keys.trim().is_empty() { "off".to_string() } else { spoken(keys) }
}

fn seg_name(seg: &Seg) -> String {
    match seg {
        Seg::Text(text) => text.to_string(),
        Seg::Icon(tool) if *tool == Tool::Select => "None".to_string(),
        Seg::Icon(tool) => tool.label().to_string(),
        Seg::Swatch(color) => {
            let name = color_name(*color);
            // Names start a sentence here; a colour without one is its code.
            let mut letters = name.chars();
            match letters.next() {
                Some(first) if !name.starts_with('#') => first.to_uppercase().chain(letters).collect(),
                _ => name,
            }
        }
        Seg::Dot(width) => format!("Size {}", *width as i32),
    }
}

/// What choosing part `part` of a set of choices does, where each choice says something of
/// its own.
fn choice_help(ctl: Ctl, part: usize) -> String {
    match ctl {
        Ctl::QuickFinish => quick_desc(part),
        Ctl::AutoTool => tool_desc(part),
        Ctl::FinishKey => finish_desc(part).to_string(),
        Ctl::EnterAction => enter_desc(part).to_string(),
        Ctl::Smoothing => smoothing_desc(part).to_string(),
        _ => String::new(),
    }
}

/// The nodes for one control. `row` is the row it sits in, which names it.
fn control_nodes(s: &State, out: &mut Spoken, c: &Control, row: Option<&Row>, at: &Placing) {
    use crate::a11y::{Node, Role};
    let ctl = c.ctl;
    let label = row.map_or(String::new(), |row| row.label.clone());
    let mut desc = row.map_or(String::new(), |row| row.desc.join(" "));
    if let Some(row) = row.filter(|row| !row.caps.is_empty()) {
        // The keys drawn beside it.
        desc = format!("{}. {desc}", row.caps.iter().map(|keys| spoken(keys)).collect::<Vec<_>>().join(" or "));
    }
    let (rect, off) = at.page(c.rect);
    let group = |out: &mut Spoken| out.say(Node::new(group_id(ctl), Role::Group, label.clone(), rect).help(desc.clone()).offscreen(off));
    match &c.kind {
        Kind::Toggle(on) => {
            // A click anywhere on its row flips it, so the row is where it is.
            let (rect, off) = row.filter(|row| row.toggles).map_or((rect, off), |row| at.page(row.rect));
            out.act(Node::new(node_id(ctl, 0), Role::Switch(*on), label, rect).help(desc).offscreen(off), ctl, 0);
        }
        Kind::Segments { segs, selected, seg_w } => {
            group(out);
            let inset = s.px(SEG_INSET);
            for (i, seg) in segs.iter().enumerate() {
                let (cell, off) = at.page(IRect::new(c.rect.x + inset + i as i32 * seg_w, c.rect.y + inset, *seg_w, c.rect.h - 2 * inset));
                let node = Node::new(node_id(ctl, i), Role::Choice(i == *selected), seg_name(seg), cell).inside(group_id(ctl)).help(choice_help(ctl, i)).offscreen(off);
                out.act(node, ctl, i);
            }
        }
        Kind::Picker(spot) => {
            group(out);
            for (i, r) in picker_spots(s, s.on_screen(c.rect)).iter().enumerate() {
                out.act(Node::new(node_id(ctl, i), Role::Choice(i == *spot), POPUP_POSITIONS[i].0, at.fixed(*r)).inside(group_id(ctl)).offscreen(off), ctl, i);
            }
        }
        Kind::BarPicker(spot) => {
            group(out);
            for (i, r) in bar_spots(s, s.on_screen(c.rect)).iter().enumerate() {
                let name = TOOLBAR_PLACES[i].0.trim_end_matches('.');
                out.act(Node::new(node_id(ctl, i), Role::Choice(i == *spot), name, at.fixed(*r)).inside(group_id(ctl)).offscreen(off), ctl, i);
            }
        }
        Kind::Button { label: on_it, .. } | Kind::Primary { label: on_it } => {
            let (name, help) = match ctl {
                Ctl::Chip(i) => (format!("Add the {} to the file name", CHIPS[i.min(CHIPS.len() - 1)].0.to_lowercase()), String::new()),
                // The row says what the button is about: "Prism 1.2.0. You have the latest version."
                _ if row.is_some() => (on_it.to_string(), format!("{label}. {desc}")),
                _ => (on_it.to_string(), String::new()),
            };
            let part = button_part(ctl, &c.kind);
            out.act(Node::new(node_id(ctl, part), Role::Button, name, rect).help(help).offscreen(off), ctl, part);
        }
        Kind::Dropdown { label: chosen } => {
            out.act(Node::new(node_id(ctl, 0), Role::Button, format!("{label}: {chosen}"), rect).help(format!("{desc} Opens a list to choose from.")).offscreen(off), ctl, 0);
        }
        Kind::Recorder(slot) => {
            let listening = s.recording == Some(*slot);
            let keys = if listening { "listening for keys".to_string() } else { spoken_keys(shortcut(&s.settings.hotkeys, *slot)) };
            let help = if listening { desc } else { format!("{desc} Press to record new keys.") };
            out.act(Node::new(node_id(ctl, 0), Role::Button, format!("{label}: {keys}"), rect).help(help).offscreen(off), ctl, 0);
            if !listening && !is_default(s, *slot) {
                // The "Reset" at its right end.
                let zone = s.measure("Reset", SMALL).0 + s.px(24.0);
                let (reset, off) = at.page(IRect::new(c.rect.right() - zone, c.rect.y, zone, c.rect.h));
                let name = format!("Reset {label} to {}", spoken_keys(&default_shortcut(*slot)));
                out.act(Node::new(node_id(ctl, 1), Role::Button, name, reset).offscreen(off), ctl, 1);
            }
        }
        Kind::ToolKey(i) => {
            let tool = Tool::ALL[(*i).min(Tool::ALL.len() - 1)];
            let key = if s.tool_listening == Some(*i) { "listening for a letter".to_string() } else { s.settings.tool_keys.key(tool).to_string() };
            // The whole cell, with the tool's name in it, rather than the small key alone.
            let (rect, off) = row.map_or((rect, off), |row| at.page(row.rect));
            out.act(Node::new(node_id(ctl, 0), Role::Button, format!("{}: {key}", tool.label()), rect).help("Press, then type the letter that picks this tool.").offscreen(off), ctl, 0);
        }
        Kind::Field(field) => {
            let mut help = desc;
            if *field == Field::FileName {
                help = format!("{help} The next one would be {}.", example_name(s));
            }
            out.act(Node::new(node_id(ctl, 0), Role::Edit, label, rect).value(shown_value(s, *field)).help(help).offscreen(off), ctl, 0);
        }
    }
}

/// What the window is showing, for a screen reader, and which control and part each node that
/// can be acted on stands for.
fn accessible(s: &State) -> (crate::a11y::Tree, Vec<(i32, Ctl, usize)>) {
    use crate::a11y::{Node, Role, Tree};
    let mut corner = POINT::default();
    if !s.hwnd.is_invalid() {
        unsafe {
            let _ = ClientToScreen(s.hwnd, &mut corner);
        }
    }
    let at = Placing { s, origin: (corner.x, corner.y) };
    let scene = &s.scene;
    let mut all = Spoken::default();

    match &s.welcome {
        None => {
            let tabs = nav_rects(s);
            let column = tabs.first().zip(tabs.last()).map_or(IRect::new(0, 0, 0, 0), |(first, last)| first.union(last));
            all.say(Node::new(NODE_TABS, Role::Tabs, "Pages", at.fixed(column)));
            for (i, r) in tabs.iter().enumerate() {
                all.act(Node::new(node_id(Ctl::Tab, i), Role::Tab(i == s.page), TABS[i], at.fixed(*r)).inside(NODE_TABS).keys("Ctrl+Tab"), Ctl::Tab, i);
            }
        }
        Some(welcome) => {
            let steps = welcome_steps(s);
            let step = steps.get(welcome.page).map_or("", |step| step.name());
            let rail = IRect::new(0, 0, rail_w(s), s.size().1);
            all.say(Node::new(NODE_STEP, Role::Text, format!("Step {} of {}: {step}", welcome.page + 1, steps.len()), at.fixed(rail)));
        }
    }

    // The page, in the order it reads: down, then across.
    let mut parts: Vec<((i32, i32), Spoken)> = Vec::new();
    for (i, heading) in scene.headings.iter().enumerate() {
        let (w, h) = s.measure(heading.text, HEADING);
        let (rect, off) = at.page(IRect::new(heading.x, heading.y, w, h));
        let mut one = Spoken::default();
        one.say(Node::new(NODE_HEADING + i as i32, Role::Heading, heading.text, rect).offscreen(off));
        // A little early, so a button on the heading's line comes after it.
        parts.push(((heading.y - s.px(8.0), heading.x), one));
    }
    for (i, note) in scene.notes.iter().enumerate() {
        let text = note.lines.join(" ");
        if text.trim().is_empty() {
            continue;
        }
        let width = note.lines.iter().map(|line| s.measure(line, note.font).0).max().unwrap_or(0);
        // A note with no place of its own is centred, as it's drawn.
        let x = if note.x < 0 { (s.size().0 - width) / 2 } else { note.x };
        let (rect, off) = at.page(IRect::new(x, note.y, width, s.line_h(note.font) * note.lines.len() as i32));
        // The page's name, at its top, is its heading.
        let role = if note.font.px >= TITLE.px { Role::Heading } else { Role::Text };
        let mut one = Spoken::default();
        one.say(Node::new(NODE_NOTE + i as i32, role, text, rect).offscreen(off));
        parts.push(((note.y, note.x), one));
    }
    if let Some((keys, others, top)) = &scene.big_caps {
        let mut said = spoken(keys);
        for other in others {
            said.push_str(&format!(", or {}", spoken(other)));
        }
        let (rect, off) = at.page(IRect::new(content_x(s), *top, content_w(s), big_caps_h(s, others)));
        let mut one = Spoken::default();
        one.say(Node::new(NODE_BIG_KEYS, Role::Text, said, rect).offscreen(off));
        parts.push(((*top, content_x(s)), one));
    }
    for (i, row) in scene.rows.iter().enumerate() {
        let mut one = Spoken::default();
        match row.ctl.and_then(|ctl| scene.controls.iter().find(|c| c.ctl == ctl)) {
            Some(c) => control_nodes(s, &mut one, c, Some(row), &at),
            None => {
                // Words alone: said in one go.
                let (rect, off) = at.page(row.rect);
                let text = if row.desc.is_empty() { row.label.clone() } else { format!("{}. {}", row.label, row.desc.join(" ")) };
                one.say(Node::new(NODE_ROW + i as i32, Role::Text, text, rect).offscreen(off));
            }
        }
        parts.push(((row.rect.y, row.rect.x), one));
    }
    // Controls that stand by themselves, beside or under a row.
    for c in &scene.controls {
        if scene.rows.iter().any(|row| row.ctl == Some(c.ctl)) {
            continue;
        }
        let mut one = Spoken::default();
        control_nodes(s, &mut one, c, None, &at);
        parts.push(((c.rect.y, c.rect.x), one));
    }
    parts.sort_by_key(|(place, _)| *place);
    for (_, part) in parts {
        all.extend(part);
    }

    for (ctl, r) in caption_rects(s) {
        let name = if ctl == Ctl::Minimize { "Minimize" } else { "Close" };
        all.act(Node::new(node_id(ctl, 0), Role::Button, name, at.fixed(r)), ctl, 0);
    }

    // The focus is on the part chosen, for a set of choices: that's the one the keys act from.
    // While a text box is open, the box itself has it.
    let focus = s.focus.filter(|_| s.editing.is_none()).map(|ctl| {
        let part = match (ctl, s.control(ctl).map(|c| &c.kind)) {
            (Ctl::Tab, _) => s.page,
            (_, Some(Kind::Segments { selected, .. })) => *selected,
            (_, Some(Kind::Picker(spot) | Kind::BarPicker(spot))) => *spot,
            (_, Some(kind)) => button_part(ctl, kind),
            _ => 0,
        };
        node_id(ctl, part)
    });
    let name = if s.welcome.is_some() { format!("Welcome to {}", crate::util::APP_NAME) } else { format!("{} Settings", crate::util::APP_NAME) };
    let focus = focus.filter(|id| all.nodes.iter().any(|node| node.id == *id));
    (Tree { name, help: String::new(), nodes: all.nodes, keyboard: true, focus }, all.acts)
}

/// Tell screen readers what the window shows now, if any has asked.
fn publish_accessible(s: &State) {
    if !s.hwnd.is_invalid() && crate::a11y::listening(s.hwnd) {
        crate::a11y::publish(s.hwnd, accessible(s).0);
    }
}

/// A screen reader asked for something to be done to the node `id`: the same as doing it by
/// hand.
fn accessible_act(s: &mut State, action: u32, id: i32) {
    use crate::a11y::{ACT_FOCUS, ACT_INVOKE, ACT_SET_VALUE, ACT_SYNC};
    // The page as it is now, even if it hasn't been drawn since it last changed.
    stage(s);
    if action == ACT_SYNC {
        publish_accessible(s);
        return;
    }
    // Text that was set comes with a ticket in place of the text box's id. It's taken before
    // anything else can turn the request away, so that it's never left for a later one.
    let (id, text) = match action {
        ACT_SET_VALUE => match crate::a11y::take_value(s.hwnd, id) {
            Some((node, text)) => (node, Some(text)),
            None => return,
        },
        _ => (id, None),
    };
    // Looked up in the window as it is now: a control that has gone since isn't acted on.
    let Some((_, ctl, part)) = accessible(s).1.into_iter().find(|(node, ..)| *node == id) else { return };
    let look_at = |s: &mut State| {
        s.focus = Some(ctl);
        s.focus_ring = true;
        if let Some(r) = s.control(ctl).map(|c| c.rect) {
            reveal(s, r);
        }
        s.invalidate();
    };
    match action {
        ACT_FOCUS => {
            end_edit(s, true);
            look_at(s);
        }
        ACT_INVOKE => {
            // The update button looks for a new version until one has come down, and from then
            // on installs it, which closes Prism. So what was asked of it has to be what it
            // does now, and the page can be behind on that: the update moves on by itself, and
            // this window doesn't always hear of it at once, while it's being dragged for one.
            // A request that's out of date is dropped, and the page catches up.
            if ctl == Ctl::Update && update_press(part, &update_phase(s)) == UpdatePress::Stale {
                s.restage();
                return;
            }
            // The captions and tabs act without taking the focus, as a click on them does.
            if !matches!(ctl, Ctl::Minimize | Ctl::Close) {
                look_at(s);
            }
            activate(s, ctl, part);
        }
        ACT_SET_VALUE => {
            let Some(text) = text else { return };
            let field = match ctl {
                Ctl::Folder => Field::Folder,
                Ctl::FileName => Field::FileName,
                _ => return,
            };
            // Whatever was being typed gives way to what was set.
            end_edit(s, false);
            look_at(s);
            set_field(s, field, text);
        }
        _ => {}
    }
    // Said now rather than at the next paint, which a minimized window never gets.
    stage(s);
    publish_accessible(s);
}

// --- The keyboard -----------------------------------------------------------------------------

/// Everything the keyboard can reach, in order.
fn focus_order(s: &State) -> Vec<Ctl> {
    let mut order = if s.welcome.is_some() { Vec::new() } else { vec![Ctl::Tab] };
    for c in &s.scene.controls {
        if !order.contains(&c.ctl) {
            order.push(c.ctl);
        }
    }
    order
}

fn move_focus(s: &mut State, back: bool) {
    let order = focus_order(s);
    let at = s.focus.and_then(|f| order.iter().position(|c| *c == f));
    let next = match (at, back) {
        (None, false) => 0,
        (None, true) => order.len() - 1,
        (Some(i), false) => (i + 1) % order.len(),
        (Some(i), true) => (i + order.len() - 1) % order.len(),
    };
    s.focus = Some(order[next]);
    s.focus_ring = true;
    if let Some(r) = s.control(order[next]).map(|c| c.rect) {
        reveal(s, r);
    }
    s.invalidate();
}

/// Left and Right on a set of choices.
fn step_choice(s: &mut State, ctl: Ctl, by: i32) {
    if ctl == Ctl::Tab {
        let page = (s.page as i32 + by).clamp(0, TABS.len() as i32 - 1) as usize;
        go_page(s, page);
        return;
    }
    let Some(c) = s.control(ctl).cloned() else { return };
    let (current, parts) = match &c.kind {
        Kind::Segments { selected, segs, .. } => (*selected, segs.len()),
        Kind::Picker(spot) => (*spot, POPUP_POSITIONS.len()),
        Kind::BarPicker(spot) => (*spot, TOOLBAR_PLACES.len()),
        _ => return,
    };
    let next = (current as i32 + by).clamp(0, parts as i32 - 1) as usize;
    if next != current {
        activate(s, ctl, next);
    }
}

fn on_key(s: &mut State, vk: u16) -> bool {
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
    let line = s.px(48.0) as f32;
    if s.welcome.is_some() {
        match vk {
            // Enter moves on, unless it's pressing something that has the focus.
            v if v == VK_RETURN.0 && s.focus.is_none() => activate(s, Ctl::Next, 0),
            v if v == VK_TAB.0 && ctrl => {}
            v if v == VK_UP.0 || v == VK_DOWN.0 || v == VK_PRIOR.0 || v == VK_NEXT.0 || v == VK_HOME.0 || v == VK_END.0 => {}
            _ => return on_settings_key(s, vk, shift, ctrl, line),
        }
        return true;
    }
    on_settings_key(s, vk, shift, ctrl, line)
}

fn on_settings_key(s: &mut State, vk: u16, shift: bool, ctrl: bool, line: f32) -> bool {
    match vk {
        v if v == VK_TAB.0 && ctrl => {
            let page = (s.page + if shift { TABS.len() - 1 } else { 1 }) % TABS.len();
            go_page(s, page);
        }
        v if v == VK_TAB.0 => move_focus(s, shift),
        v if v == VK_ESCAPE.0 => unsafe {
            let _ = PostMessageW(Some(s.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        v if v == VK_SPACE.0 || v == VK_RETURN.0 => {
            if let Some(ctl) = s.focus {
                s.focus_ring = true;
                match s.control(ctl).map(|c| c.kind.clone()) {
                    Some(Kind::Segments { .. } | Kind::Picker(_) | Kind::BarPicker(_)) => {}
                    _ if ctl == Ctl::Tab => {}
                    // Out of view, nobody has seen what the update button says: the press
                    // brings it into view, and the next one is of what's there.
                    _ if ctl == Ctl::Update && s.update_drawn == UNSEEN => {
                        if let Some(r) = s.control(ctl).map(|c| c.rect) {
                            reveal(s, r);
                        }
                        s.restage();
                    }
                    // The update button as it was drawn: see `State::update_drawn`.
                    _ => activate(s, ctl, if ctl == Ctl::Update { s.update_drawn } else { 0 }),
                }
            }
        }
        v if v == VK_LEFT.0 || v == VK_RIGHT.0 => {
            let by = if v == VK_LEFT.0 { -1 } else { 1 };
            if let Some(ctl) = s.focus {
                s.focus_ring = true;
                step_choice(s, ctl, by);
            }
        }
        // In the column of pages, reached by keyboard, Up and Down move between them. After a
        // click they scroll the page, as anyone reading on would expect.
        v if (v == VK_UP.0 || v == VK_DOWN.0) && s.focus == Some(Ctl::Tab) && s.focus_ring && s.welcome.is_none() => {
            step_choice(s, Ctl::Tab, if v == VK_UP.0 { -1 } else { 1 });
        }
        v if v == VK_UP.0 => scroll_by(s, -line),
        v if v == VK_DOWN.0 => scroll_by(s, line),
        v if v == VK_PRIOR.0 => scroll_by(s, -(s.view_h() as f32 * 0.85)),
        v if v == VK_NEXT.0 => scroll_by(s, s.view_h() as f32 * 0.85),
        v if v == VK_HOME.0 => scroll_by(s, -1e9),
        v if v == VK_END.0 => scroll_by(s, 1e9),
        _ => return false,
    }
    true
}

// --- The mouse --------------------------------------------------------------------------------

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

fn on_mouse_move(s: &mut State, x: i32, y: i32) {
    if !s.tracking_leave {
        let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: s.hwnd, dwHoverTime: 0 };
        unsafe {
            let _ = TrackMouseEvent(&mut track);
        }
        s.tracking_leave = true;
    }
    if let Some(grab) = s.thumb_grab {
        if let Some((_, th)) = thumb(s) {
            let (_, height) = s.size();
            let inset = s.px(8.0);
            let track = (height - s.header_h() - 2 * inset - th).max(1) as f32;
            let at = (y - grab - s.header_h() - inset) as f32 / track;
            s.scroll_to = (at * s.max_scroll()).clamp(0.0, s.max_scroll()).round();
            s.scroll = s.scroll_to;
            place_edit(s);
            wake_bar(s);
            s.invalidate();
        }
        return;
    }
    let found = hit(s, x, y);
    let (width, _) = s.size();
    let near = y > s.header_h() && x >= width - s.px(14.0) && s.max_scroll() > 0.0;
    if near != s.near_bar {
        s.near_bar = near;
        if near {
            wake_bar(s);
        }
        animate(s);
    }
    let hover = match found {
        Hit::Control(ctl, part) => Some((ctl, part)),
        _ => None,
    };
    let row = match found {
        Hit::Row(ctl) => Some(ctl),
        Hit::Control(ctl, _) if s.scene.rows.iter().any(|r| r.ctl == Some(ctl)) => Some(ctl),
        _ => None,
    };
    if row != s.hover_row {
        s.hover_row = row;
        animate(s);
    }
    if hover != s.hover {
        // Some descriptions say what's under the pointer.
        let describes = |h: Option<(Ctl, usize)>| matches!(h, Some((Ctl::AutoTool | Ctl::PopupPosition | Ctl::ToolbarPlace | Ctl::StartColor | Ctl::StartWidth, _)));
        if describes(hover) || describes(s.hover) {
            s.scene_stale = true;
        }
        s.hover = hover;
        animate(s);
    }
}

fn on_mouse_down(s: &mut State, x: i32, y: i32) {
    s.focus_ring = false;
    let found = hit(s, x, y);
    // A click anywhere else stops listening for keys, and closes the text box.
    let keeps = |ctl: Ctl| matches!(found, Hit::Control(c, _) if c == ctl);
    if let Some(slot) = s.recording
        && !keeps(Ctl::Recorder(slot))
    {
        stop_recording(s);
    }
    if let Some(i) = s.tool_listening
        && !keeps(Ctl::ToolKey(i))
    {
        stop_tool_listening(s);
        s.tool_note = None;
    }
    if let Some(field) = s.editing {
        let chip = matches!(found, Hit::Control(Ctl::Chip(_), _)) && field == Field::FileName;
        if !keeps(field_ctl(field)) && !chip {
            end_edit(s, true);
        }
    }
    match found {
        Hit::Thumb => {
            if let Some((ty, _)) = thumb(s) {
                s.thumb_grab = Some(y - ty);
                unsafe {
                    SetCapture(s.hwnd);
                }
            }
        }
        Hit::Track => {
            let page = s.view_h() as f32 * 0.85;
            let above = thumb(s).is_some_and(|(ty, _)| y < ty);
            scroll_by(s, if above { -page } else { page });
        }
        Hit::Control(ctl @ (Ctl::Folder | Ctl::FileName), _) => {
            let field = if ctl == Ctl::Folder { Field::Folder } else { Field::FileName };
            begin_edit(s, field, Some(x));
        }
        Hit::Control(ctl, part) => {
            s.pressed = Some((ctl, part));
            if !matches!(ctl, Ctl::Chip(_)) || s.editing.is_none() {
                unsafe {
                    let _ = SetFocus(Some(s.hwnd));
                }
            }
            // A page clicked keeps the focus, so Tab goes on from it. Up and Down still scroll.
            if !matches!(ctl, Ctl::Minimize | Ctl::Close) {
                s.focus = Some(ctl);
            }
            unsafe {
                SetCapture(s.hwnd);
            }
            animate(s);
        }
        Hit::Row(ctl) => {
            let toggles = s.scene.rows.iter().any(|r| r.ctl == Some(ctl) && r.toggles);
            unsafe {
                let _ = SetFocus(Some(s.hwnd));
            }
            if toggles {
                s.pressed = Some((ctl, 0));
                s.focus = Some(ctl);
                unsafe {
                    SetCapture(s.hwnd);
                }
            }
            animate(s);
        }
        Hit::Caption | Hit::None => unsafe {
            let _ = SetFocus(Some(s.hwnd));
        },
    }
}

fn on_mouse_up(s: &mut State, x: i32, y: i32) {
    // Taken before letting go of the mouse: that sends WM_CAPTURECHANGED, which clears them.
    let (grab, pressed) = (s.thumb_grab.take(), s.pressed.take());
    unsafe {
        let _ = ReleaseCapture();
    }
    if grab.is_some() {
        animate(s);
        return;
    }
    let Some((ctl, part)) = pressed else { return };
    let found = hit(s, x, y);
    let same = match found {
        Hit::Control(c, p) => c == ctl && (p == part || matches!(c, Ctl::Tab)),
        Hit::Row(c) => c == ctl,
        _ => false,
    };
    // Choices take where the button came up, so a slide along them still lands.
    let part = match found {
        Hit::Control(c, p) if c == ctl => p,
        _ => part,
    };
    animate(s);
    if same {
        activate(s, ctl, part);
    }
}

// --- The window -------------------------------------------------------------------------------

fn create_edit_font(s: &State) -> HFONT {
    let face = wide(ui_face());
    unsafe {
        CreateFontW(
            -(BODY.px * s.scale).round() as i32,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

/// The text box's background: a field being edited, solid, so the native text box matches it.
fn edit_background(p: &Palette) -> Rgba {
    over(p.bg, p.ink(0.06))
}

fn apply_palette(s: &mut State) {
    s.palette = Palette::current().with_accent(s.settings.accent);
    s.anims.still = !motion_allowed();
    unsafe {
        if !s.edit_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(s.edit_brush.0));
        }
        s.edit_brush = CreateSolidBrush(colorref(edit_background(&s.palette)));
        if !s.hwnd.is_invalid() {
            let dark: BOOL = s.palette.dark.into();
            let _ = DwmSetWindowAttribute(s.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, std::mem::size_of::<BOOL>() as u32);
            if !s.palette.high_contrast {
                let caption = colorref(s.palette.bg);
                let border = colorref(over(s.palette.bg, s.palette.ink(0.12)));
                let _ = DwmSetWindowAttribute(s.hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, 4);
                let _ = DwmSetWindowAttribute(s.hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);
            }
        }
    }
    s.restage();
}

fn apply_scale(s: &mut State, dpi: u32) {
    // Scroll positions are in pixels: keep each page at the same place in its content.
    let ratio = dpi as f32 / 96.0 / s.scale;
    s.scroll *= ratio;
    s.scroll_to *= ratio;
    s.page_scroll.iter_mut().for_each(|y| *y *= ratio);
    s.scale = dpi as f32 / 96.0;
    unsafe {
        if !s.edit_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(s.edit_font.0));
        }
        s.edit_font = create_edit_font(s);
        if !s.edit.is_invalid() {
            SendMessageW(s.edit, WM_SETFONT, Some(WPARAM(s.edit_font.0 as usize)), Some(LPARAM(1)));
            SendMessageW(s.edit, EM_SETMARGINS, Some(WPARAM(3)), Some(LPARAM(0)));
        }
    }
    s.restage();
}

fn resize_canvas(s: &mut State) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(s.hwnd, &mut client);
    }
    let (w, h) = (client.right - client.left, client.bottom - client.top);
    if s.canvas.as_ref().is_some_and(|c| c.w == w && c.h == h) {
        return;
    }
    s.canvas = Canvas::new(w, h);
    s.canvas_size = (w, h);
    s.restage();
    place_edit(s);
}

fn on_paint(s: &mut State) {
    let painting = Instant::now();
    let moving = s.anims.tick();
    // Scrolling glides toward where it's headed.
    let mut scrolling = false;
    let gap = s.scroll_to - s.scroll;
    if gap.abs() > 0.5 {
        // By the time that really passed, so a late frame catches up instead of the glide
        // stuttering. The first frame of a glide moves as one at 120 Hz would.
        let now = Instant::now();
        let dt = s.scroll_frame.map_or(1.0 / 120.0, |at| (now - at).as_secs_f32()).clamp(0.001, 0.05);
        s.scroll_frame = Some(now);
        s.scroll += gap * (1.0 - (-dt * SCROLL_RATE).exp());
        if (s.scroll_to - s.scroll).abs() <= 0.5 {
            s.scroll = s.scroll_to;
        }
        scrolling = true;
    } else {
        s.scroll = s.scroll_to;
        s.scroll_frame = None;
    }
    if scrolling {
        place_edit(s);
    }
    render(s);
    publish_accessible(s);
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(s.hwnd, &mut ps);
        if let Some(c) = &s.canvas {
            let _ = GdiFlush();
            let _ = BitBlt(dc, 0, 0, c.w, c.h, Some(c.dc), 0, 0, SRCCOPY);
        }
        crate::util::log(&format!("settings: painted in {:?}", painting.elapsed()));
        let _ = EndPaint(s.hwnd, &ps);
        if moving || scrolling || s.anims.busy() || logo_progress(s) < 1.0 {
            // In step with the screen: wait for it to show this frame, then draw the next. A
            // timer ticks every 15.6 ms whatever the screen does, which shows as judder. Input
            // still comes first, as Windows only paints when nothing else is waiting.
            if DwmFlush().is_ok() {
                let _ = KillTimer(Some(s.hwnd), ANIM_TIMER);
                s.invalidate();
            } else {
                SetTimer(Some(s.hwnd), ANIM_TIMER, FRAME_MS, None);
            }
        } else {
            let _ = KillTimer(Some(s.hwnd), ANIM_TIMER);
            s.anims.settle();
        }
    }
}

/// Asks the window to lay its page out again: posted by [`refresh`] when it couldn't do so itself.
const WM_RESTAGE: u32 = WM_APP + 0x41;
/// The settings were read again: see [`settings_changed`].
const WM_SETTINGS: u32 = WM_APP + 0x42;

unsafe extern "system" fn settings_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match crate::crash::guard(|| unsafe { handle_message(hwnd, message, wparam, lparam) }) {
        Some(result) => result,
        None => {
            // Something in here panicked. Close this window; the rest of Prism carries on.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            crate::crash::report("Settings");
            LRESULT(0)
        }
    }
}

unsafe fn handle_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        // These need nothing from the state, so they're answered even while it's in use.
        match message {
            // The whole window is ours to draw: no frame, but Windows' shadow, corners and snapping.
            WM_NCCALCSIZE if wparam.0 != 0 => return LRESULT(0),
            WM_NCACTIVATE => return DefWindowProcW(hwnd, message, wparam, LPARAM(-1)),
            WM_ERASEBKGND => return LRESULT(1),
            // A screen reader that has asked before is answered from what was last published.
            WM_GETOBJECT if crate::a11y::listening(hwnd) => {
                return crate::a11y::on_get_object(hwnd, wparam, lparam).unwrap_or_else(|| DefWindowProcW(hwnd, message, wparam, lparam));
            }
            WM_DESTROY => {
                for current in [&CURRENT, &CURRENT_WELCOME] {
                    current.with(|c| {
                        if c.get() == Some(hwnd) {
                            c.set(None);
                        }
                    });
                }
                crate::a11y::forget(hwnd);
                let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const RefCell<State>;
                if !raw.is_null() {
                    // The window lets go of its state, which cleans up after itself (see `Drop`)
                    // once whoever destroyed the window from inside a handler has finished too.
                    drop(Rc::from_raw(raw));
                }
                return LRESULT(0);
            }
            // Alt+F4 and the window's own menu. Windows sends WM_CLOSE from inside its answer to
            // this, which would stand aside below if this had the window's state at the time: what
            // was being typed would be lost, and the welcome would come back.
            WM_SYSCOMMAND if wparam.0 & 0xFFF0 == SC_CLOSE as usize => return DefWindowProcW(hwnd, message, wparam, lparam),
            _ => {}
        }
        let Some(shared) = shared(hwnd) else {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        };
        // In use: this message came from Windows while a handler further up the stack was still
        // at work. That handler carries on with what it was doing, so this one stands aside.
        // While the folder picker is open, that goes for what a screen reader asks to be done
        // here too, just as a click on this window does nothing until the picker has closed.
        let Ok(mut state) = shared.try_borrow_mut() else {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        };
        let s = &mut *state;
        match message {
            WM_GETOBJECT => {
                // The first time one asks: say what's here before answering, so it has
                // something to read straight away.
                if lparam.0 as i32 == windows::Win32::UI::Accessibility::UiaRootObjectId {
                    stage(s);
                    crate::a11y::publish(hwnd, accessible(s).0);
                }
                if let Some(result) = crate::a11y::on_get_object(hwnd, wparam, lparam) {
                    return result;
                }
            }
            crate::a11y::WM_A11Y_ACT => {
                accessible_act(s, wparam.0 as u32, lparam.0 as i32);
                return LRESULT(0);
            }
            WM_SETTINGS => {
                if let Some(now) = app::settings_snapshot().filter(|_| !s.preview) {
                    take_settings(s, now);
                }
                return LRESULT(0);
            }
            WM_RESTAGE => {
                s.restage();
                return LRESULT(0);
            }
            WM_NCHITTEST => {
                let mut point = POINT { x: xy(lparam).0, y: xy(lparam).1 };
                let _ = ScreenToClient(hwnd, &mut point);
                return LRESULT(if hit(s, point.x, point.y) == Hit::Caption { HTCAPTION as isize } else { HTCLIENT as isize });
            }
            WM_PAINT => {
                on_paint(s);
                return LRESULT(0);
            }
            WM_SIZE => resize_canvas(s),
            WM_TIMER => {
                match wparam.0 {
                    ANIM_TIMER => s.invalidate(),
                    TEXT_TIMER => commit_text(s),
                    SAVED_TIMER => {
                        let _ = KillTimer(Some(hwnd), SAVED_TIMER);
                        // The text stays while it fades.
                        s.saved_on = false;
                        animate(s);
                    }
                    BAR_TIMER => {
                        let _ = KillTimer(Some(hwnd), BAR_TIMER);
                        BAR_AWAKE.with(|b| b.set(false));
                        animate(s);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let (x, y) = xy(lparam);
                on_mouse_move(s, x, y);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                s.tracking_leave = false;
                if s.thumb_grab.is_none() {
                    s.hover = None;
                    s.hover_row = None;
                    s.near_bar = false;
                    s.scene_stale = true;
                    animate(s);
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = xy(lparam);
                on_mouse_down(s, x, y);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = xy(lparam);
                on_mouse_up(s, x, y);
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                if s.thumb_grab.is_some() || s.pressed.is_some() {
                    s.thumb_grab = None;
                    s.pressed = None;
                    animate(s);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let mut lines = 3u32;
                let _ = SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some(&mut lines as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
                let step = s.px(22.0) as f32 * lines.clamp(1, 10) as f32;
                scroll_by(s, -delta / 120.0 * step);
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR
                if s.swallow_keys && swallow_after_recording(s, message, lparam) =>
            {
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP if s.recording.is_some() => {
                let slot = s.recording.unwrap_or(0);
                let key = wparam.0 as u16;
                let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
                if down {
                    // Print Screen only ever arrives as a release; see below.
                    if !is_repeat(lparam) && key != VK_SNAPSHOT.0 {
                        keys_pressed(s, slot, key);
                    }
                } else if key == VK_SNAPSHOT.0 {
                    keys_pressed(s, slot, key);
                } else {
                    note_held(s);
                }
                return LRESULT(0);
            }
            WM_CHAR | WM_SYSCHAR if s.recording.is_some() || s.tool_listening.is_some() => return LRESULT(0),
            WM_KEYDOWN | WM_SYSKEYDOWN if s.tool_listening.is_some() => {
                if !is_repeat(lparam) {
                    let i = s.tool_listening.unwrap_or(0);
                    tool_key_pressed(s, i, wparam.0 as u16);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if held_on_update(s, vk, is_repeat(lparam)) || on_key(s, vk) {
                    return LRESULT(0);
                }
            }
            WM_CHAR => return LRESULT(0),
            WM_COMMAND => {
                let code = (wparam.0 >> 16) as u32;
                if HWND(lparam.0 as *mut _) == s.edit && code == EN_CHANGE && s.editing.is_some() {
                    SetTimer(Some(hwnd), TEXT_TIMER, TEXT_SAVE_DELAY_MS, None);
                    if s.editing == Some(Field::FileName) {
                        // The example under it follows the typing. The setting doesn't, until
                        // it's saved: that's how `set_field` knows there's something to save.
                        s.invalidate();
                    }
                }
                return LRESULT(0);
            }
            WM_CTLCOLOREDIT => {
                let dc = HDC(wparam.0 as *mut _);
                SetTextColor(dc, colorref(s.palette.text));
                SetBkColor(dc, colorref(edit_background(&s.palette)));
                return LRESULT(s.edit_brush.0 as isize);
            }
            WM_SETFOCUS => {
                if s.editing.is_some() {
                    // Back from another window, into the box being typed in.
                    let _ = SetFocus(Some(s.edit));
                }
            }
            WM_KILLFOCUS => {
                if HWND(wparam.0 as *mut _) != s.edit {
                    stop_recording(s);
                    stop_tool_listening(s);
                }
            }
            WM_DPICHANGED => {
                apply_scale(s, (wparam.0 & 0xFFFF) as u32);
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                resize_canvas(s);
                return LRESULT(0);
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
                apply_palette(s);
            }
            WM_CLOSE => {
                stop_recording(s);
                end_edit(s, true);
                // However the welcome is closed, it's been seen.
                let capture = s.welcome.as_ref().map(|w| w.capture_after);
                if let Some(capture) = capture.filter(|_| !s.preview) {
                    if !s.settings.onboarded {
                        app::update_settings(|settings| settings.onboarded = true);
                    }
                    let _ = DestroyWindow(hwnd);
                    if capture {
                        // Once the welcome is off the screen, so it isn't in the capture.
                        app::run_soon(app::Command::Region);
                    }
                    return LRESULT(0);
                }
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

fn register_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(settings_proc),
            hInstance: instance.into(),
            lpszClassName: w!("PrismSettings"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&class);
    });
}

/// The DPI and work area of the screen to open on: the pointer's.
fn screen_to_open_on(preview: bool) -> (u32, Option<RECT>) {
    if preview {
        return (PREVIEW_DPI.get().unwrap_or_else(|| unsafe { GetDpiForSystem() }), None);
    }
    unsafe {
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = GetMonitorInfoW(monitor, &mut info).as_bool().then_some(info.rcWork);
        (dpi_x, work)
    }
}

/// Opens Settings, or brings it forward if it's already open.
pub fn open(_main: HWND, _page: usize) {
    if let Some(existing) = CURRENT.with(|c| c.get()) {
        unsafe {
            let _ = ShowWindow(existing, SW_RESTORE);
            crate::util::force_foreground(existing);
        }
        return;
    }
    let started = Instant::now();
    let Some(settings) = app::settings_snapshot() else { return };
    if let Some(hwnd) = build(settings, false, false) {
        crate::util::log(&format!("settings: built in {:?}", started.elapsed()));
        CURRENT.with(|c| c.set(Some(hwnd)));
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            crate::util::force_foreground(hwnd);
        }
        crate::util::log(&format!("settings: shown in {:?}", started.elapsed()));
    }
}

/// Opens the welcome, or brings it forward if it's already open.
pub fn open_welcome() {
    if let Some(existing) = CURRENT_WELCOME.with(|c| c.get()) {
        unsafe {
            let _ = ShowWindow(existing, SW_RESTORE);
            crate::util::force_foreground(existing);
        }
        return;
    }
    let Some(settings) = app::settings_snapshot() else { return };
    if let Some(hwnd) = build(settings, false, true) {
        CURRENT_WELCOME.with(|c| c.set(Some(hwnd)));
        with_state(hwnd, |s| {
            // The logo turns from when it's on screen.
            if let Some(w) = &mut s.welcome {
                w.opened = Instant::now();
            }
            animate(s);
        });
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            crate::util::force_foreground(hwnd);
        }
    }
}

/// Closes Settings, saving anything still being typed.
pub fn close() {
    if let Some(hwnd) = CURRENT.with(|c| c.get()) {
        unsafe {
            SendMessageW(hwnd, WM_CLOSE, None, None);
        }
    }
}

/// For the message loop: keys for the text box that mean leaving it, which it would only beep at.
pub fn eats_key(message: &MSG) -> bool {
    let Some(hwnd) = CURRENT.with(|c| c.get()) else { return false };
    with_state(hwnd, |s| edit_key(s, hwnd, message)).unwrap_or(false)
}

fn edit_key(s: &mut State, hwnd: HWND, message: &MSG) -> bool {
    if message.hwnd != s.edit || s.edit.is_invalid() {
        return false;
    }
    if message.message != WM_KEYDOWN {
        return false;
    }
    let key = message.wParam.0 as u16;
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    match key {
        k if k == VK_TAB.0 => {
            end_edit(s, true);
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 && s.welcome.is_none() {
                // Ctrl+Tab changes page here too, as it does everywhere else in the window.
                let page = (s.page + if shift { TABS.len() - 1 } else { 1 }) % TABS.len();
                go_page(s, page);
            } else {
                move_focus(s, shift);
            }
            true
        }
        k if k == VK_RETURN.0 => {
            end_edit(s, true);
            s.focus_ring = true;
            true
        }
        k if k == VK_ESCAPE.0 => {
            // Leaves the box as it was saved last.
            end_edit(s, false);
            s.focus_ring = true;
            true
        }
        _ => false,
    }
}

fn build(settings: Settings, preview: bool, welcome: bool) -> Option<HWND> {
    register_class();
    let (dpi, work) = screen_to_open_on(preview);
    let scale = dpi as f32 / 96.0;
    let (w0, h0) = if welcome { (WELCOME_W, WELCOME_H) } else { (WIDTH, HEIGHT) };
    let mut width = (w0 * scale).round() as i32;
    let mut height = (h0 * scale).round() as i32;
    let (mut x, mut y) = (-32000, -32000);
    if let Some(work) = work {
        width = width.min(work.right - work.left - (16.0 * scale) as i32);
        height = height.min(work.bottom - work.top - (16.0 * scale) as i32);
        x = work.left + (work.right - work.left - width) / 2;
        y = work.top + (work.bottom - work.top - height) / 2;
    }
    let title = wide(&if welcome { format!("Welcome to {}", crate::util::APP_NAME) } else { format!("{} Settings", crate::util::APP_NAME) });
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let ex = if preview { WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE } else { WINDOW_EX_STYLE(0) };
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(ex, w!("PrismSettings"), PCWSTR(title.as_ptr()), style, x, y, width, height, None, None, Some(instance.into()), None).ok()?;
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            10,
            10,
            Some(hwnd),
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or_default();
        let margins = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 1, cyBottomHeight: 0 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        // Opens and closes at once, without Windows' zoom and fade, which take a fifth of a second.
        let instant = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &instant as *const _ as *const _, std::mem::size_of::<BOOL>() as u32);
        let shared: Shared = Rc::new(RefCell::new(State {
            hwnd,
            scale: GetDpiForWindow(hwnd).max(96) as f32 / 96.0,
            palette: Palette::current(),
            font: GdiText::with_face(ui_face()),
            canvas: None,
            settings,
            autostart: if preview { false } else { crate::system::autostart_enabled() },
            key_trouble: Vec::new(),
            scene: Scene::default(),
            scene_stale: true,
            anims: Anims::default(),
            scroll: 0.0,
            scroll_to: 0.0,
            scroll_frame: None,
            page: 0,
            page_scroll: [0.0; 4],
            hover: None,
            update_drawn: 0,
            hover_row: None,
            pressed: None,
            thumb_grab: None,
            near_bar: false,
            tracking_leave: false,
            focus: None,
            focus_ring: false,
            recording: None,
            held: String::new(),
            swallow_keys: false,
            slot_notes: Default::default(),
            print_screen_problem: None,
            tool_listening: None,
            tool_note: None,
            saved: None,
            saved_on: false,
            editing: None,
            edit,
            edit_font: HFONT::default(),
            edit_brush: HBRUSH::default(),
            preview,
            welcome: welcome.then(|| Welcome { page: 0, forward: true, opened: Instant::now(), capture_after: false }),
            imports: if preview { Vec::new() } else { crate::import::find() },
            import_pick: 0,
            import_undo: None,
            canvas_size: (width, height),
        }));
        // The window's own count of its state: see `shared`.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize);
        let mut state = shared.borrow_mut();
        let s = &mut *state;
        if preview {
            s.scale = scale;
        }
        apply_scale(s, (s.scale * 96.0).round() as u32);
        apply_palette(s);
        // Frame change, so the whole window becomes client area.
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        resize_canvas(s);
        render(s);
        Some(hwnd)
    }
}

// --- Developer preview ------------------------------------------------------------------------

/// `prism.exe --preview-settings <tab>[-winkey|-printkey|-recording|-problem|-saved|-end|-light|-hover|-at150] <out.png>`:
/// draws Settings off-screen to a PNG and exits. Nothing is saved and nothing global is touched:
/// no hotkeys, hook, tray icon or registry writes. The settings shown are read from the settings
/// file, or the defaults if there isn't one.
pub fn preview(what: &str, out: &Path) -> i32 {
    let mut parts = what.split('-');
    let tab_key = parts.next().unwrap_or("general");
    let extras: Vec<&str> = parts.collect();
    // "welcome0" to "welcome3": a page of the welcome.
    let welcome_page = tab_key.strip_prefix("welcome").map(|n| n.parse::<usize>().unwrap_or(0));
    let tab = match welcome_page {
        Some(_) => 0,
        None => match TAB_KEYS.iter().position(|key| *key == tab_key) {
            Some(tab) => tab,
            None => return 2,
        },
    };
    let path = crate::util::data_dir().join("settings.json");
    let settings = match Settings::read(&path, 1, Settings::load) {
        Loaded::Ok(settings) | Loaded::Missing(settings) | Loaded::Invalid(settings, _) | Loaded::Unreadable(settings, _) => settings,
    };
    // "at150": at 150%, whatever this screen is at.
    PREVIEW_DPI.set(extras.iter().find_map(|e| e.strip_prefix("at")?.parse::<u32>().ok()).map(|percent| percent * 96 / 100));
    let Some(hwnd) = build(settings, true, welcome_page.is_some()) else { return 3 };
    let Some(shared) = shared(hwnd) else { return 3 };
    let mut state = shared.borrow_mut();
    let s = &mut *state;
    if extras.contains(&"light") {
        s.palette = LIGHT.with_accent(s.settings.accent);
    }
    // "narrow": as squeezed as on a 1280 pixel screen at 200%.
    if extras.contains(&"narrow") {
        let (_, h) = s.size();
        unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, s.px(624.0), h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        resize_canvas(s);
        s.scene_stale = true;
    }
    // Other apps to import from, before choosing a welcome page, as they add one: "import" is
    // Greenshot and Lightshot, as examples, and "found" is what's really on this computer.
    if extras.iter().any(|e| matches!(*e, "import" | "imported")) {
        let ini = "[Core]\nRegionHotkey=PrintScreen\nFullscreenHotkey=Ctrl + PrintScreen\nLastregionHotkey=Shift + PrintScreen\n\
                   Destinations=FileNoDialog,Clipboard\nCaptureMousepointer=False\nOutputFileFilenamePattern=${capturetime:d\"yyyy-MM-dd HH_mm_ss\"}-${title}\n";
        let found = prism_core::import::greenshot(ini, &|_| None);
        s.imports = vec![
            crate::import::Other { app: prism_core::import::App::Greenshot, found, running: true },
            crate::import::Other { app: prism_core::import::App::Lightshot, found: prism_core::import::lightshot(), running: false },
        ];
    }
    if extras.contains(&"found") {
        s.imports = crate::import::find();
    }
    s.scene_stale = true;
    s.anims.still = true;
    render(s);
    match welcome_page {
        Some(page) => welcome_go(s, page),
        None => {
            go_page(s, tab);
        }
    }
    for extra in &extras {
        match *extra {
            "checking" => PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(crate::update::Phase::Checking)),
            "uptodate" => PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(crate::update::Phase::UpToDate)),
            "downloading" => PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(crate::update::Phase::Downloading("1.1.0".into()))),
            "ready" => PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(crate::update::Phase::Ready("1.1.0".into()))),
            "failed" => PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(crate::update::Phase::Failed("Couldn't reach GitHub. Check your connection.".into()))),
            // The first app found, brought over.
            "imported" => import_or_undo(s),
            // Snipping Tool's keys as taken.
            "winkey" => s.settings.take_win_shift_s = true,
            "printkey" => s.settings.take_print_screen = true,
            "recording" => start_recording(s, 0),
            "problem" => s.slot_notes[0] = Some("Ctrl+Alt+S is already used by another app, so Ctrl+Alt+Shift+S still works. Click to try another.".into()),
            "saved" => {
                s.saved = Some(("Saved".into(), false));
                s.saved_on = true;
            }
            "end" => {
                s.scroll_to = s.max_scroll();
                s.scroll = s.scroll_to;
            }
            "hover" => {
                // The first row of the page, lit.
                if let Some(row) = s.scene.rows.first() {
                    s.hover_row = row.ctl;
                }
                s.near_bar = true;
                BAR_AWAKE.with(|b| b.set(true));
            }
            // "move744x222", "press744x222" and "click374x84": the pointer, at 100% scale from the window's corner.
            other => {
                let at = |rest: &str| {
                    let (x, y) = rest.split_once('x')?;
                    Some((s.px(x.parse().ok()?), s.px(y.parse().ok()?)))
                };
                if let Some(by) = other.strip_prefix("scroll").and_then(|n| n.parse::<f32>().ok()) {
                    render(s);
                    s.scroll_to = (s.scroll_to + by * s.scale).clamp(0.0, s.max_scroll());
                    s.scroll = s.scroll_to;
                } else if let Some((x, y)) = other.strip_prefix("move").and_then(at) {
                    render(s);
                    on_mouse_move(s, x, y);
                } else if let Some((x, y)) = other.strip_prefix("press").and_then(at) {
                    render(s);
                    on_mouse_move(s, x, y);
                    on_mouse_down(s, x, y);
                } else if let Some((x, y)) = other.strip_prefix("click").and_then(at) {
                    render(s);
                    on_mouse_move(s, x, y);
                    on_mouse_down(s, x, y);
                    on_mouse_up(s, x, y);
                    s.scroll = s.scroll_to;
                }
            }
        }
    }
    s.scene_stale = true;
    render(s);
    if extras.contains(&"saved") || extras.contains(&"hover") {
        // Fades start where they're headed in the preview.
        let keys: Vec<Key> = s.anims.map.keys().copied().collect();
        for key in keys {
            if let Some(a) = s.anims.map.get_mut(&key) {
                a.value = a.target;
            }
        }
        render(s);
    }
    if let Some(dump) = std::env::var_os("PRISM_DUMP") {
        let mut text = format!("scroll {} max {} height {}\n", s.scroll, s.max_scroll(), s.scene.height);
        for r in &s.scene.rows {
            text += &format!("row {:?} {}\n", r.rect, r.label);
        }
        let _ = std::fs::write(dump, text);
    }
    let Some(canvas) = &s.canvas else { return 4 };
    let mut pixels = unsafe { std::slice::from_raw_parts(canvas.bits, (canvas.w * canvas.h * 4) as usize).to_vec() };
    pixels.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    let (w, h) = (canvas.w as u32, canvas.h as u32);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    let Some(image) = prism_core::Image::from_bgra(w, h, pixels) else { return 6 };
    let Ok(png) = prism_core::image::encode_png(&image) else { return 6 };
    if std::fs::write(out, png).is_err() {
        return 7;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A screen reader knows a control by its number, so two with the same one are the same to it.
    #[test]
    fn every_control_has_a_number_of_its_own() {
        use Ctl::*;
        let mut all = vec![
            Tab, Minimize, Close, Back, Next, Autostart, Accent, CheckUpdates, Update, TakeKey(WindowsKey::WinShiftS), TakeKey(WindowsKey::PrintScreen), WinSearch, ResetToolKeys, LiveCapture, Magnifier,
            Cursor, QuickFinish, AutoTool, StartColor, StartWidth, Smoothing, FinishKey, EnterAction, SaveCopies, Notify, PopupPosition, ToolbarPlace, Folder, Browse, OpenFolder, FileName, ImportFrom, Import,
            Report,
        ];
        all.extend((0..10).map(Recorder));
        all.extend((0..10).map(Chip));
        all.extend((0..40).map(ToolKey));
        let mut seen = std::collections::HashMap::new();
        for ctl in all {
            if let Some(other) = seen.insert(ctl_number(ctl), ctl) {
                panic!("{ctl:?} and {other:?} have the same number");
            }
        }
    }

    #[test]
    fn every_shortcut_field_reads_and_writes_its_own_setting() {
        let mut keys = Hotkeys::default();
        for slot in 0..SHORTCUTS.len() {
            set_shortcut(&mut keys, slot, &format!("Ctrl+F{}", slot + 1));
        }
        assert_eq!((keys.region.as_str(), keys.screen.as_str(), keys.text.as_str(), keys.last.as_str(), keys.last_markup.as_str()), ("Ctrl+F1", "Ctrl+F2", "Ctrl+F3", "Ctrl+F4", "Ctrl+F5"));
        for slot in 0..SHORTCUTS.len() {
            assert_eq!(shortcut(&keys, slot), format!("Ctrl+F{}", slot + 1));
        }
        assert_eq!(default_shortcut(0), "Ctrl+Alt+S");
        assert_eq!(default_shortcut(1), "Shift+PrintScreen");
    }

    #[test]
    fn tab_keys_match_the_tabs() {
        assert_eq!(TAB_KEYS.len(), TABS.len());
        for (key, name) in TAB_KEYS.iter().zip(TABS) {
            assert_eq!(*key, name.to_lowercase());
        }
    }

    #[test]
    fn the_first_tool_choice_means_none() {
        assert_eq!(auto_tool_of(0), None);
        assert_eq!(auto_tool_choice(None), 0);
        for tool in Tool::ALL.into_iter().filter(|t| *t != Tool::Select) {
            assert_eq!(auto_tool_of(auto_tool_choice(Some(tool))), Some(tool));
        }
    }

    #[test]
    fn glides_and_fades_arrive_without_overshooting() {
        let mut anims = Anims::default();
        anims.follow(Key::Divider, 0.0, SLOW_FADE);
        anims.follow(Key::Slide(Ctl::Tab), 0.0, GLIDE);
        anims.follow(Key::Divider, 1.0, SLOW_FADE);
        anims.follow(Key::Slide(Ctl::Tab), 3.0, GLIDE);
        let mut overshot = false;
        let mut frames = 0;
        // At 60 Hz, a long frame for these.
        for _ in 0..200 {
            anims.last = Some(Instant::now() - Duration::from_millis(16));
            anims.tick();
            overshot |= anims.value(Key::Slide(Ctl::Tab)) > 3.0 || anims.value(Key::Divider) > 1.0;
            frames += 1;
            if !anims.busy() {
                break;
            }
        }
        assert_eq!(anims.value(Key::Divider), 1.0);
        assert_eq!(anims.value(Key::Slide(Ctl::Tab)), 3.0);
        assert!(!overshot, "nothing overshoots: motion eases out and stops");
        // Settled well within half a second.
        assert!(frames < 30, "took {frames} frames");
    }

    #[test]
    fn a_glide_sent_somewhere_new_turns_without_a_jump() {
        let mut anims = Anims::default();
        anims.follow(Key::Slide(Ctl::Tab), 0.0, GLIDE);
        anims.follow(Key::Slide(Ctl::Tab), 3.0, GLIDE);
        for _ in 0..4 {
            anims.last = Some(Instant::now() - Duration::from_millis(8));
            anims.tick();
        }
        let before = anims.value(Key::Slide(Ctl::Tab));
        anims.follow(Key::Slide(Ctl::Tab), 0.0, GLIDE);
        anims.last = Some(Instant::now() - Duration::from_millis(3));
        anims.tick();
        let after = anims.value(Key::Slide(Ctl::Tab));
        assert!((after - before).abs() < 0.2, "{before} to {after} in one 300 Hz frame");
    }

    #[test]
    fn a_glide_sent_nearer_mid_flight_never_passes_it() {
        // General to Saving, changed to Shortcuts 24 ms in: the fill stops at Shortcuts.
        let mut anims = Anims::default();
        anims.follow(Key::Slide(Ctl::Tab), 0.0, GLIDE);
        anims.follow(Key::Slide(Ctl::Tab), 3.0, GLIDE);
        for _ in 0..3 {
            anims.last = Some(Instant::now() - Duration::from_millis(8));
            anims.tick();
        }
        anims.follow(Key::Slide(Ctl::Tab), 1.0, GLIDE);
        for _ in 0..60 {
            anims.last = Some(Instant::now() - Duration::from_millis(4));
            anims.tick();
            let at = anims.value(Key::Slide(Ctl::Tab));
            assert!(at <= 1.0 + 1e-4, "went past to {at}");
        }
        assert_eq!(anims.value(Key::Slide(Ctl::Tab)), 1.0);
    }

    /// How far apart two colours are, as the accessibility guidelines measure it: 1 for the
    /// same colour, 21 for black on white.
    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let light = |c: Rgba| {
            let part = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(c.r) + 0.7152 * part(c.g) + 0.0722 * part(c.b)
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn a_switch_that_is_off_can_still_be_seen() {
        // Light: the track against the page, and the knob against the track.
        let track = switch_off(&LIGHT, 0.0);
        assert!(contrast(track, LIGHT.bg) >= 3.0, "the track on the page: {}", contrast(track, LIGHT.bg));
        assert!(contrast(switch_knob_off(&LIGHT), track) >= 3.0, "the knob on the track: {}", contrast(switch_knob_off(&LIGHT), track));
        // Under the pointer the row behind it darkens a little, and the track with it.
        let lit_row = over(LIGHT.bg, LIGHT.ink(0.05));
        assert!(contrast(switch_off(&LIGHT, 1.0), lit_row) >= 3.0);
        // Dark: the knob is what shows.
        assert!(contrast(switch_knob_off(&DARK), switch_off(&DARK, 0.0)) >= 3.0);
        // And a switch that's on, in both.
        for p in [LIGHT, DARK] {
            assert!(contrast(p.accent, p.bg) >= 3.0);
            assert!(contrast(p.on_accent, p.accent) >= 3.0);
        }
    }

    /// A Settings window nobody sees, as the developer preview makes one: nothing it does is
    /// saved or touches Windows.
    struct Hidden {
        hwnd: HWND,
        state: Shared,
    }

    impl Hidden {
        fn new(welcome: bool) -> Hidden {
            let hwnd = build(Settings::default(), true, welcome).expect("a window");
            let state = shared(hwnd).expect("its state");
            state.borrow_mut().anims.still = true;
            Hidden { hwnd, state }
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    /// What a screen reader is told must hold together: one id each, parents that are there,
    /// a name for everything, and something to do behind everything that says it can be done.
    fn check_tree(s: &State, what: &str) -> crate::a11y::Tree {
        use crate::a11y::Role;
        let (tree, acts) = accessible(s);
        let mut ids = std::collections::HashSet::new();
        for node in &tree.nodes {
            assert!(ids.insert(node.id), "{what}: two nodes share the id {} ({})", node.id, node.name);
            assert!(!node.name.trim().is_empty(), "{what}: node {} has no name", node.id);
            let does = !matches!(node.role, Role::Text | Role::Heading | Role::Group | Role::Tabs);
            assert_eq!(does, acts.iter().any(|(id, ..)| *id == node.id), "{what}: \"{}\" and what it does don't match", node.name);
        }
        for node in &tree.nodes {
            if let Some(parent) = node.parent {
                assert!(ids.contains(&parent), "{what}: \"{}\" sits in something that isn't there", node.name);
            }
        }
        for control in &s.scene.controls {
            assert!(acts.iter().any(|(_, ctl, _)| *ctl == control.ctl), "{what}: {:?} can't be reached", control.ctl);
        }
        if let Some(focus) = tree.focus {
            assert!(ids.contains(&focus), "{what}: the focus is on something that isn't there");
        }
        tree
    }

    #[test]
    fn a_typed_file_name_is_a_change_to_save() {
        let window = Hidden::new(false);
        let edit = {
            let mut state = window.state.borrow_mut();
            let s = &mut *state;
            let page = (0..TABS.len()).find(|page| {
                go_page(s, *page);
                s.control(Ctl::FileName).is_some()
            });
            assert!(page.is_some(), "the page with the file name");
            begin_edit(s, Field::FileName, None);
            assert_eq!(s.editing, Some(Field::FileName));
            s.edit
        };
        let before = Settings::default().file_name;
        // With everything selected, typing takes its place. Windows calls the window back for
        // each letter, so its state is free meanwhile.
        for letter in "mine".encode_utf16() {
            unsafe {
                SendMessageW(edit, WM_CHAR, Some(WPARAM(letter as usize)), Some(LPARAM(1)));
            }
        }
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        assert_eq!(edit_text(edit), "mine");
        assert_eq!(s.settings.file_name, before, "not the setting yet, or there'd be nothing to save");
        assert_eq!(example_name(s), "mine.png");
        commit_text(s);
        assert_eq!(s.settings.file_name, "mine");
        end_edit(s, true);
        assert_eq!(s.settings.file_name, "mine");
        set_field(s, Field::FileName, " ".into());
        assert_eq!(s.settings.file_name, before, "emptied, it's the usual name again");
    }

    #[test]
    fn settings_read_again_reach_an_open_window_and_its_text_box() {
        let window = Hidden::new(false);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        go_page(s, TAB_KEYS.iter().position(|key| *key == "saving").unwrap());
        begin_edit(s, Field::FileName, None);
        // Opened but not typed in: closing it mustn't put the old name over the new.
        take_settings(s, Settings { file_name: "theirs".into(), ..Settings::default() });
        assert_eq!(edit_text(s.edit), "theirs");
        end_edit(s, true);
        assert_eq!(s.settings.file_name, "theirs");
        // Typed in: what was typed stays, and is what's saved.
        begin_edit(s, Field::FileName, None);
        unsafe {
            let _ = SetWindowTextW(s.edit, w!("typed"));
        }
        take_settings(s, Settings { file_name: "newer".into(), ..Settings::default() });
        end_edit(s, true);
        assert_eq!(s.settings.file_name, "typed");
    }

    #[test]
    fn closing_with_alt_f4_keeps_what_was_typed() {
        let window = Hidden::new(false);
        let edit = {
            let mut state = window.state.borrow_mut();
            let s = &mut *state;
            go_page(s, TAB_KEYS.iter().position(|key| *key == "saving").unwrap());
            begin_edit(s, Field::FileName, None);
            s.edit
        };
        unsafe {
            SendMessageW(edit, WM_CHAR, Some(WPARAM('x' as usize)), Some(LPARAM(1)));
            SendMessageW(window.hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_CLOSE as usize)), None);
            assert!(!IsWindow(Some(window.hwnd)).as_bool(), "it closed");
        }
        assert_eq!(window.state.borrow().settings.file_name, "x");
    }

    #[test]
    fn every_page_is_read_out_in_full() {
        let window = Hidden::new(false);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        for (page, name) in TABS.iter().enumerate() {
            go_page(s, page);
            let tree = check_tree(s, name);
            assert_eq!(tree.name, "Prism Settings");
            let tabs: Vec<_> = tree.nodes.iter().filter(|node| matches!(node.role, crate::a11y::Role::Tab(_))).collect();
            assert_eq!(tabs.iter().map(|tab| tab.name.as_str()).collect::<Vec<_>>(), TABS);
            assert_eq!(tabs.iter().position(|tab| tab.role == crate::a11y::Role::Tab(true)), Some(page), "{name}");
            // Every row on the page is said, whether or not it holds a control. A button says
            // what it does, and what it's about after that.
            for row in &s.scene.rows {
                assert!(tree.nodes.iter().any(|node| node.name.contains(&row.label) || node.help.contains(&row.label)), "{name}: nothing says \"{}\"", row.label);
            }
            for close in ["Minimize", "Close"] {
                assert!(tree.nodes.iter().any(|node| node.name == close && node.role == crate::a11y::Role::Button), "{name}: no {close}");
            }
        }
    }

    #[test]
    fn every_step_of_the_welcome_is_read_out() {
        let window = Hidden::new(true);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        let steps = welcome_steps(s).len();
        assert!(steps >= 3);
        for step in 0..steps {
            welcome_go(s, step);
            stage(s);
            let tree = check_tree(s, &format!("step {step}"));
            assert_eq!(tree.name, "Welcome to Prism");
            assert!(tree.nodes.iter().any(|node| node.name.starts_with(&format!("Step {} of {steps}", step + 1))), "step {step} doesn't say where it is");
            assert!(tree.nodes.iter().any(|node| node.id == node_id(Ctl::Next, 0)), "step {step} has no way on");
            assert_eq!(tree.nodes.iter().any(|node| node.id == node_id(Ctl::Back, 0)), step > 0, "step {step}");
        }
        // The button that moves on does so when a screen reader presses it.
        welcome_go(s, 0);
        stage(s);
        accessible_act(s, crate::a11y::ACT_INVOKE, node_id(Ctl::Next, 0));
        assert_eq!(s.welcome.as_ref().map(|w| w.page), Some(1));
        accessible_act(s, crate::a11y::ACT_INVOKE, node_id(Ctl::Back, 0));
        assert_eq!(s.welcome.as_ref().map(|w| w.page), Some(0));
    }

    #[test]
    fn what_a_screen_reader_does_is_what_a_click_does() {
        use crate::a11y::{ACT_FOCUS, ACT_INVOKE, Role};
        let window = Hidden::new(false);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        let role_of = |s: &State, id: i32| accessible(s).0.nodes.into_iter().find(|node| node.id == id).map(|node| node.role);

        // A tab.
        accessible_act(s, ACT_INVOKE, node_id(Ctl::Tab, 2));
        assert_eq!(s.page, 2);
        assert_eq!(role_of(s, node_id(Ctl::Tab, 2)), Some(Role::Tab(true)));

        // A switch, there and back.
        let was = s.settings.magnifier;
        assert_eq!(role_of(s, node_id(Ctl::Magnifier, 0)), Some(Role::Switch(was)));
        accessible_act(s, ACT_INVOKE, node_id(Ctl::Magnifier, 0));
        assert_eq!(s.settings.magnifier, !was);
        assert_eq!(role_of(s, node_id(Ctl::Magnifier, 0)), Some(Role::Switch(!was)));
        assert_eq!(s.focus, Some(Ctl::Magnifier), "the focus goes where the screen reader acted");
        accessible_act(s, ACT_INVOKE, node_id(Ctl::Magnifier, 0));
        assert_eq!(s.settings.magnifier, was);

        // One of a set of choices.
        let other = FINISH_KEYS.iter().position(|(_, key)| *key != s.settings.finish_key).expect("another key");
        accessible_act(s, ACT_INVOKE, node_id(Ctl::FinishKey, other));
        assert_eq!(s.settings.finish_key, FINISH_KEYS[other].1);
        assert_eq!(role_of(s, node_id(Ctl::FinishKey, other)), Some(Role::Choice(true)));
        assert_eq!(accessible(s).0.focus, Some(node_id(Ctl::FinishKey, other)), "the chosen one has the focus");

        // Moving the focus alone changes nothing.
        let before = s.settings.clone();
        accessible_act(s, ACT_FOCUS, node_id(Ctl::Cursor, 0));
        assert_eq!(s.focus, Some(Ctl::Cursor));
        assert!(s.settings == before);

        // Something that has left the page isn't acted on.
        go_page(s, 0);
        accessible_act(s, ACT_INVOKE, node_id(Ctl::Magnifier, 0));
        assert_eq!(s.settings.magnifier, was);
    }

    #[test]
    fn a_request_to_look_for_an_update_is_never_taken_for_one_to_install_it() {
        use crate::update::Phase;
        let window = Hidden::new(false);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        let (look, install) = (node_id(Ctl::Update, 0), node_id(Ctl::Update, 1));
        // The stand-in for the update goes when the test ends, however it ends.
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                PREVIEW_UPDATE.with(|p| *p.borrow_mut() = None);
            }
        }
        let _reset = Reset;
        let said = |s: &State, id: i32| accessible(s).0.nodes.into_iter().find(|node| node.id == id).map(|node| node.name);
        // Laid out afresh and drawn, as the window is when it hears the update has moved on.
        let show = |s: &mut State, phase: Phase| {
            PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(phase));
            s.restage();
            render(s);
        };

        // The page with the update on it.
        show(s, Phase::UpToDate);
        let page = (0..TABS.len()).find(|page| {
            go_page(s, *page);
            stage(s);
            said(s, look).is_some()
        });
        assert!(page.is_some(), "no page has the update button");
        assert_eq!((said(s, look).as_deref(), said(s, install)), (Some("Check now"), None));
        check_tree(s, "up to date");

        // A new version has come down. The button installs it now, and is another node, so
        // what a screen reader asked of "Check now" a moment ago finds nothing to press.
        show(s, Phase::Ready("9.9.9".into()));
        assert_eq!((said(s, look), said(s, install).as_deref()), (None, Some("Install now")));
        check_tree(s, "ready");
        s.focus = None;
        accessible_act(s, crate::a11y::ACT_INVOKE, look);
        assert_eq!(s.focus, None, "nothing was pressed");
        // With the keyboard on the button, the focus is on the node that's there.
        s.focus = Some(Ctl::Update);
        assert_eq!(accessible(s).0.focus, Some(install));

        // And the other way: the download was cleared away, and a late "Install now" does nothing.
        show(s, Phase::Failed("Couldn't start the installer. Try again.".into()));
        assert_eq!((said(s, look).as_deref(), said(s, install)), (Some("Try again"), None));
        s.focus = None;
        accessible_act(s, crate::a11y::ACT_INVOKE, install);
        assert_eq!(s.focus, None, "nothing was pressed");

        // The page can be behind: the update moves on by itself, and this window doesn't always
        // hear of it at once. Then "Check now" is still the node the page has, and what's asked
        // of it still isn't taken for "Install now".
        show(s, Phase::UpToDate);
        PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(Phase::Ready("9.9.9".into())));
        assert_eq!(said(s, look).as_deref(), Some("Check now"), "the page hasn't caught up");
        s.focus = None;
        accessible_act(s, crate::a11y::ACT_INVOKE, look);
        assert_eq!(s.focus, None, "nothing was pressed");
        // And the page catches up there and then.
        stage(s);
        assert_eq!((said(s, look), said(s, install).as_deref()), (None, Some("Install now")));

        // A click, or Enter with the keyboard on the button, is held to the same. What a press
        // does goes by which button it was made of: only one of "Install now" installs, and
        // only while there's something to install.
        let (ready, failed) = (Phase::Ready("9.9.9".into()), Phase::Failed("Couldn't start the installer. Try again.".into()));
        assert_eq!(update_press(1, &ready), UpdatePress::Install);
        assert_eq!(update_press(0, &ready), UpdatePress::Stale);
        assert_eq!(update_press(1, &failed), UpdatePress::Stale);
        assert_eq!(update_press(0, &failed), UpdatePress::Look);
        for (phase, does) in [
            (Phase::Idle, UpdatePress::Look),
            (Phase::UpToDate, UpdatePress::Look),
            (Phase::Available("9.9.9".into()), UpdatePress::OpenPage),
            (Phase::Checking, UpdatePress::Nothing),
            (Phase::Downloading("9.9.9".into()), UpdatePress::Nothing),
            (Phase::Installing, UpdatePress::Nothing),
        ] {
            assert_eq!((update_press(0, &phase), update_press(1, &phase)), (does, UpdatePress::Stale), "{phase:?}");
        }

        // With the page behind, a press is dropped and the page is to catch up.
        show(s, Phase::UpToDate);
        PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(ready.clone()));
        assert!(!s.scene_stale);
        activate(s, Ctl::Update, 0);
        assert!(s.scene_stale, "the press was dropped");
        // The other way too: "Install now" is on the page, and the download has gone.
        show(s, ready.clone());
        PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(failed.clone()));
        activate(s, Ctl::Update, 1);
        assert!(s.scene_stale, "the press was dropped");
        // A press on a button that says what it does is let through, and the page stays.
        show(s, ready.clone());
        activate(s, Ctl::Update, 1);
        assert!(!s.scene_stale);

        // A click is of the button under the pointer as the mouse button went down. Held on
        // "Downloading…" until the download is in, it comes up on another button, and that
        // isn't a click on "Install now".
        show(s, Phase::Downloading("9.9.9".into()));
        let at = s.control(Ctl::Update).map(|c| s.on_screen(c.rect)).expect("the button");
        let (x, y) = (at.x + at.w / 2, at.y + at.h / 2);
        assert_eq!(hit(s, x, y), Hit::Control(Ctl::Update, 0));
        on_mouse_down(s, x, y);
        assert_eq!(s.pressed, Some((Ctl::Update, 0)));
        show(s, ready.clone());
        assert_eq!(hit(s, x, y), Hit::Control(Ctl::Update, 1), "another button is under the pointer now");
        on_mouse_up(s, x, y);
        assert!(s.pressed.is_none() && !s.scene_stale, "nothing was pressed, so nothing was asked of the page either");
        // And if the page hasn't been drawn again by then, the press is dropped as above.
        show(s, Phase::Downloading("9.9.9".into()));
        on_mouse_down(s, x, y);
        PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(ready.clone()));
        on_mouse_up(s, x, y);
        assert!(s.scene_stale, "the press was dropped");

        // The page can also be laid out ahead of its picture: what a screen reader asks does
        // that, and the window is drawn only once nothing else is waiting. A click or a key
        // press that gets in between is of the button that's on the screen, "Downloading…",
        // whatever the page has by then.
        show(s, Phase::Downloading("9.9.9".into()));
        PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(ready.clone()));
        s.restage();
        accessible_act(s, crate::a11y::ACT_SYNC, 0);
        assert_eq!((said(s, look), said(s, install).as_deref()), (None, Some("Install now")), "the page has moved on");
        assert!(!s.scene_stale);
        assert_eq!(hit(s, x, y), Hit::Control(Ctl::Update, 0), "and the picture hasn't");
        on_mouse_down(s, x, y);
        on_mouse_up(s, x, y);
        assert!(s.scene_stale, "the click was dropped");
        stage(s);
        s.focus = Some(Ctl::Update);
        on_settings_key(s, VK_RETURN.0, false, false, 0.0);
        assert!(s.scene_stale, "and so was the key press");
        // Once it's drawn, "Install now" is the button a press is of.
        render(s);
        assert_eq!(hit(s, x, y), Hit::Control(Ctl::Update, 1));

        // Scrolled out of view, with the keyboard still on it, the button is drawn as nothing:
        // what it says by now hasn't been seen. Enter brings it into view instead of pressing
        // it, and once it's drawn there the next Enter is of what it says.
        // A window short enough for the page to scroll, as on a small screen.
        let (w, _) = s.size();
        unsafe {
            let _ = SetWindowPos(s.hwnd, None, 0, 0, w, s.px(260.0), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        resize_canvas(s);
        render(s);
        let (header, height) = (s.header_h(), s.size().1);
        let page_rect = s.control(Ctl::Update).map(|c| c.rect).expect("the button");
        let hidden = |s: &State| s.on_screen(page_rect).bottom() <= header || s.on_screen(page_rect).y >= height;
        let spot = [0.0, s.max_scroll()].into_iter().find(|&at| {
            s.scroll_to = at;
            s.scroll = at;
            hidden(s)
        });
        assert!(spot.is_some(), "the button can be scrolled out of view");
        // Only its edge in view, the label still out of it: not seen either.
        let at = s.scroll;
        let edge = if s.on_screen(page_rect).y >= height { s.px(4.0) as f32 } else { -(s.px(4.0) as f32) };
        let sliver = [at + (s.on_screen(page_rect).y - height) as f32 + edge, at - (header - s.on_screen(page_rect).bottom()) as f32 + edge];
        let sliver = if s.on_screen(page_rect).y >= height { sliver[0] } else { sliver[1] };
        s.scroll_to = sliver;
        s.scroll = sliver;
        assert!(!hidden(s), "a sliver of it is in view");
        render(s);
        assert_eq!(s.update_drawn, UNSEEN, "but not its label");
        // Cut off at the bottom edge with its label just in view, it's seen: what it says can
        // be read, so a press is of it. A pixel further down, and it isn't.
        let label = "Install now";
        let (_, ink_bottom) = label_ink(s, label, STRONG).expect("its picture");
        let ink_end = |s: &State| {
            let r = s.on_screen(page_rect);
            r.y + (r.h - s.measure(label, STRONG).1) / 2 + ink_bottom
        };
        let label_at_edge = s.scroll + (ink_end(s) - height) as f32;
        for (by, seen) in [(0.0, true), (-1.0, false)] {
            s.scroll_to = label_at_edge + by;
            s.scroll = s.scroll_to;
            assert_eq!(ink_end(s) - height, -(by as i32), "placed as meant");
            assert!(s.on_screen(page_rect).bottom() > height, "the button itself is cut off");
            render(s);
            assert_eq!(s.update_drawn != UNSEEN, seen, "label {by} px past the edge");
        }
        s.scroll_to = at;
        s.scroll = at;
        render(s);
        assert_eq!(s.update_drawn, UNSEEN);
        assert_eq!(update_press(UNSEEN, &ready), UpdatePress::Stale);
        s.focus = Some(Ctl::Update);
        let before = s.scroll_to;
        on_settings_key(s, VK_RETURN.0, false, false, 0.0);
        assert_ne!(s.scroll_to, before, "brought into view, and nothing pressed");
        s.scroll = s.scroll_to;
        render(s);
        assert!(!hidden(s));
        assert_eq!(s.update_drawn, 1, "\"Install now\" is on the screen now");

        // The same for a key held down on the button: only a press of its own counts.
        s.focus = Some(Ctl::Update);
        assert!(held_on_update(s, VK_RETURN.0, true) && held_on_update(s, VK_SPACE.0, true));
        assert!(!held_on_update(s, VK_RETURN.0, false), "a fresh press goes through");
        assert!(!held_on_update(s, VK_TAB.0, true), "other keys repeat as ever");
        s.focus = Some(Ctl::CheckUpdates);
        assert!(!held_on_update(s, VK_SPACE.0, true), "and so do these keys on other controls");
        // The keyboard presses the button that's drawn: "Install now" as itself.
        s.focus = Some(Ctl::Update);
        PREVIEW_UPDATE.with(|p| *p.borrow_mut() = Some(failed.clone()));
        assert!(!s.scene_stale);
        on_settings_key(s, VK_RETURN.0, false, false, 0.0);
        assert!(s.scene_stale, "pressed as \"Install now\", which it no longer is, and dropped");
    }

    /// What a screen reader is told of one of Snipping Tool's keys: its switch, and what's said
    /// under it.
    fn key_row(s: &mut State, key: WindowsKey) -> Option<(crate::a11y::Role, String)> {
        stage(s);
        accessible(s).0.nodes.into_iter().find(|node| node.id == node_id(Ctl::TakeKey(key), 0)).map(|node| (node.role, node.help))
    }

    #[test]
    fn each_of_snipping_tools_keys_has_a_switch_of_its_own() {
        use crate::a11y::{ACT_INVOKE, Role};
        // On the Shortcuts page, and on the welcome's page that asks.
        for welcome in [false, true] {
            let window = Hidden::new(welcome);
            let mut state = window.state.borrow_mut();
            let s = &mut *state;
            if welcome {
                let step = welcome_steps(s).iter().position(|step| *step == Step::Shortcut).expect("the page that asks");
                welcome_go(s, step);
            } else {
                go_page(s, 1);
            }
            let on = |s: &mut State| WindowsKey::ALL.map(|key| key_row(s, key).map(|(role, _)| role));
            assert_eq!(on(s), [Some(Role::Switch(false)); 2], "neither until it's asked for");
            accessible_act(s, ACT_INVOKE, node_id(Ctl::TakeKey(WindowsKey::WinShiftS), 0));
            assert_eq!(on(s), [Some(Role::Switch(true)), Some(Role::Switch(false))]);
            accessible_act(s, ACT_INVOKE, node_id(Ctl::TakeKey(WindowsKey::PrintScreen), 0));
            assert_eq!(on(s), [Some(Role::Switch(true)); 2]);
            accessible_act(s, ACT_INVOKE, node_id(Ctl::TakeKey(WindowsKey::WinShiftS), 0));
            assert_eq!(on(s), [Some(Role::Switch(false)), Some(Role::Switch(true))]);
            assert!(!s.settings.take_win_shift_s && s.settings.take_print_screen);
        }
    }

    #[test]
    fn the_welcome_asks_which_keys_open_prism() {
        let window = Hidden::new(true);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        let step = welcome_steps(s).iter().position(|step| *step == Step::Shortcut).expect("the page that asks");
        welcome_go(s, step);
        stage(s);
        assert_eq!(s.scene.notes[0].lines, ["Which keys should open Prism?"]);
        // Win+Shift+S first, then Print Screen, then one of your own.
        let asked: Vec<_> = s.scene.rows.iter().filter_map(|row| row.ctl).collect();
        assert_eq!(asked, [Ctl::TakeKey(WindowsKey::WinShiftS), Ctl::TakeKey(WindowsKey::PrintScreen), Ctl::Recorder(0)]);
        // All of it fits without scrolling, with everything on.
        for key in WindowsKey::ALL {
            s.settings.set_takes(key, true);
        }
        s.restage();
        stage(s);
        assert_eq!(s.max_scroll(), 0.0);
    }

    #[test]
    fn print_screen_goes_by_its_switch() {
        let window = Hidden::new(false);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        go_page(s, 1);
        let before = s.settings.clone();
        // Not as Prism's own region shortcut, where it would be dropped at the next start.
        use_shortcut(s, 0, "PrintScreen".into());
        assert!(s.settings == before && s.slot_notes[0].is_some());
        // Nor either key for something else, while it opens Prism.
        s.settings.take_print_screen = true;
        s.settings.take_win_shift_s = true;
        let before = s.settings.clone();
        use_shortcut(s, 1, "PrintScreen".into());
        use_shortcut(s, 2, "Win+Shift+S".into());
        assert!(s.settings == before && s.slot_notes[1].is_some() && s.slot_notes[2].is_some());
        // And a shortcut that already has the key keeps it, and says so, until it's changed.
        s.settings.take_print_screen = false;
        s.settings.hotkeys.screen = "PrintScreen".into();
        s.slot_notes = Default::default();
        activate(s, Ctl::TakeKey(WindowsKey::PrintScreen), 0);
        assert!(!s.settings.take_print_screen && s.slot_notes[1].is_some());
        s.settings.hotkeys.screen = String::new();
        activate(s, Ctl::TakeKey(WindowsKey::PrintScreen), 0);
        assert!(s.settings.take_print_screen);
    }

    #[test]
    fn why_a_key_was_left_alone_is_said_as_it_was() {
        use app::{NotNoted, Takeover};
        let window = Hidden::new(false);
        let mut state = window.state.borrow_mut();
        let s = &mut *state;
        go_page(s, 1);
        // Turned on, and Win+Shift+S wasn't taken.
        for key in WindowsKey::ALL {
            s.settings.set_takes(key, true);
        }
        let mut left_alone = |how: Takeover| {
            note_key_trouble(s, &Applied { windows_keys: vec![(WindowsKey::WinShiftS, how), (WindowsKey::PrintScreen, Takeover::Done)], ..Applied::default() });
            s.restage();
            let (_, other) = key_row(s, WindowsKey::PrintScreen).expect("its row");
            assert!(other.ends_with(KEY_ON), "the other key is fine, and says so: {other}");
            key_row(s, WindowsKey::WinShiftS).expect("its row").1
        };
        // Windows wouldn't say how it was set: nothing about Prism's own file.
        let unread = left_alone(Takeover::NotNoted(NotNoted::Unread));
        assert!(unread.ends_with(KEY_UNREAD) && !unread.contains("settings file"), "{unread}");
        // The note couldn't be saved: that's the file to look at.
        let unsaved = left_alone(Takeover::NotNoted(NotNoted::Unsaved));
        assert!(unsaved.ends_with(KEY_NOT_NOTED) && unsaved.contains("settings file"), "{unsaved}");
        // Noted, and Windows wouldn't give it up.
        let failed = left_alone(Takeover::Failed);
        assert!(failed.ends_with(KEY_FAILED), "{failed}");
        // Tried again, and it went through.
        let taken = left_alone(Takeover::Done);
        assert!(taken.ends_with(KEY_ON), "{taken}");
    }

    /// A UI Automation client on a thread of its own, as a screen reader is in a process of its
    /// own, reads the window and works it. This goes through Windows, not only the tree above.
    #[test]
    fn a_screen_reader_can_read_and_work_the_window() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::Accessibility::{
            CUIAutomation8, IUIAutomation5, IUIAutomationElement, IUIAutomationEventHandler, IUIAutomationEventHandler_Impl, IUIAutomationInvokePattern,
            IUIAutomationNotificationEventHandler, IUIAutomationNotificationEventHandler_Impl, IUIAutomationPropertyChangedEventHandler,
            IUIAutomationPropertyChangedEventHandler_Impl, IUIAutomationSelectionItemPattern, IUIAutomationSelectionPattern, IUIAutomationTogglePattern,
            IUIAutomationValuePattern, NotificationKind,
            NotificationProcessing, ToggleState_On, TreeScope_Descendants, TreeScope_Subtree, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID, UIA_EVENT_ID,
            UIA_EditControlTypeId, UIA_InvokePatternId, UIA_PROPERTY_ID, UIA_SelectionItem_ElementSelectedEventId, UIA_SelectionItemPatternId,
            UIA_SelectionPatternId, UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_ToggleToggleStatePropertyId,
            UIA_TogglePatternId, UIA_ValuePatternId,
        };
        use windows::core::{BSTR, Interface, Ref, implement};

        /// What a screen reader is told as things change, passed on in words.
        #[implement(IUIAutomationPropertyChangedEventHandler, IUIAutomationEventHandler, IUIAutomationNotificationEventHandler)]
        struct Listener(Mutex<mpsc::Sender<String>>);

        impl Listener_Impl {
            fn heard(&self, what: String) {
                if let Ok(tell) = self.0.lock() {
                    let _ = tell.send(what);
                }
            }
        }

        fn name_of(part: Ref<IUIAutomationElement>) -> String {
            part.as_ref().and_then(|part| unsafe { part.CurrentName() }.ok()).map(|name| name.to_string()).unwrap_or_default()
        }

        impl IUIAutomationPropertyChangedEventHandler_Impl for Listener_Impl {
            fn HandlePropertyChangedEvent(&self, sender: Ref<IUIAutomationElement>, property: UIA_PROPERTY_ID, new: &VARIANT) -> windows::core::Result<()> {
                if property == UIA_ToggleToggleStatePropertyId {
                    let on = i32::try_from(new).ok() == Some(ToggleState_On.0);
                    self.heard(format!("{} is {}", name_of(sender), if on { "on" } else { "off" }));
                }
                Ok(())
            }
        }

        impl IUIAutomationEventHandler_Impl for Listener_Impl {
            fn HandleAutomationEvent(&self, sender: Ref<IUIAutomationElement>, event: UIA_EVENT_ID) -> windows::core::Result<()> {
                if event == UIA_SelectionItem_ElementSelectedEventId {
                    self.heard(format!("{} is chosen", name_of(sender)));
                }
                Ok(())
            }
        }

        impl IUIAutomationNotificationEventHandler_Impl for Listener_Impl {
            fn HandleNotificationEvent(&self, _: Ref<IUIAutomationElement>, _: NotificationKind, _: NotificationProcessing, said: &BSTR, _: &BSTR) -> windows::core::Result<()> {
                self.heard(format!("says {said}"));
                Ok(())
            }
        }

        let (tell, hear) = mpsc::channel::<isize>();
        // Set to have the window say something of its own accord.
        let speak = Arc::new(AtomicBool::new(false));
        let spoken_for = speak.clone();
        let window = std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let hwnd = build(Settings::default(), true, false).expect("a window");
            tell.send(hwnd.0 as isize).unwrap();
            let mut message = MSG::default();
            while IsWindow(Some(hwnd)).as_bool() {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                if spoken_for.swap(false, Ordering::Relaxed) {
                    crate::a11y::announce(hwnd, "Saved");
                }
                MsgWaitForMultipleObjects(None, false, 20, QS_ALLINPUT);
            }
        });
        let hwnd = HWND(hear.recv().expect("the window") as *mut _);

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation5 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).expect("UI Automation");
            let root = uia.ElementFromHandle(hwnd).expect("the window's element");
            assert_eq!(root.CurrentName().unwrap().to_string(), "Prism Settings");

            let (tell_events, events) = mpsc::channel::<String>();
            let on_change: IUIAutomationPropertyChangedEventHandler = Listener(Mutex::new(tell_events)).into();
            uia.AddPropertyChangedEventHandlerNativeArray(&root, TreeScope_Subtree, None, &on_change, &[UIA_ToggleToggleStatePropertyId]).expect("listening for switches");
            let on_event: IUIAutomationEventHandler = on_change.cast().unwrap();
            uia.AddAutomationEventHandler(UIA_SelectionItem_ElementSelectedEventId, &root, TreeScope_Subtree, None, &on_event).expect("listening for choices");
            let on_said: IUIAutomationNotificationEventHandler = on_change.cast().unwrap();
            uia.AddNotificationEventHandler(&root, TreeScope_Subtree, None, &on_said).expect("listening for what's said");
            let hears = |what: &str| {
                let started = Instant::now();
                loop {
                    let left = Duration::from_secs(10).saturating_sub(started.elapsed());
                    match events.recv_timeout(left) {
                        Ok(heard) if heard == what => return,
                        Ok(_) => {}
                        Err(_) => panic!("was never told \"{what}\""),
                    }
                }
            };

            let everything = uia.CreateTrueCondition().unwrap();
            let read = || -> Vec<(UIA_CONTROLTYPE_ID, String, IUIAutomationElement)> {
                let found = root.FindAll(TreeScope_Descendants, &everything).expect("the window's parts");
                (0..found.Length().unwrap_or(0))
                    .filter_map(|i| found.GetElement(i).ok())
                    .map(|part| (part.CurrentControlType().unwrap_or_default(), part.CurrentName().map(|name| name.to_string()).unwrap_or_default(), part))
                    .collect()
            };
            let find = |kind: UIA_CONTROLTYPE_ID, name: &str| read().into_iter().find(|(k, n, _)| *k == kind && n == name).map(|(.., part)| part);
            let until = |what: &str, done: &dyn Fn() -> bool| {
                let started = Instant::now();
                while !done() {
                    assert!(started.elapsed() < Duration::from_secs(10), "waited too long for {what}");
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            let chosen = |part: &IUIAutomationElement| {
                let pattern: IUIAutomationSelectionItemPattern = part.GetCurrentPatternAs(UIA_SelectionItemPatternId).expect("something to choose");
                pattern.CurrentIsSelected().unwrap().as_bool()
            };

            // The pages, with the first one chosen.
            for (i, name) in TABS.iter().enumerate() {
                let tab = find(UIA_TabItemControlTypeId, name).unwrap_or_else(|| panic!("no {name} tab"));
                assert_eq!(chosen(&tab), i == 0, "{name}");
            }
            // The set of tabs says which page is showing, for a reader that asks it rather than
            // each tab.
            let showing = || {
                let tabs = read().into_iter().find(|(kind, ..)| *kind == UIA_TabControlTypeId).map(|(.., part)| part).expect("the set of tabs");
                let pattern: IUIAutomationSelectionPattern = tabs.GetCurrentPatternAs(UIA_SelectionPatternId).expect("a set of tabs says which is chosen");
                assert!(!pattern.CurrentCanSelectMultiple().unwrap().as_bool() && pattern.CurrentIsSelectionRequired().unwrap().as_bool());
                let chosen = pattern.GetCurrentSelection().expect("the chosen tab");
                assert_eq!(chosen.Length().unwrap(), 1);
                chosen.GetElement(0).unwrap().CurrentName().unwrap().to_string()
            };
            assert_eq!(showing(), TABS[0]);

            // Choosing another page brings what's on it.
            let capturing = find(UIA_TabItemControlTypeId, "Capturing").unwrap();
            capturing.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId).unwrap().Select().unwrap();
            until("the Capturing page", &|| find(UIA_TabItemControlTypeId, "Capturing").is_some_and(|tab| chosen(&tab)));
            assert!(!chosen(&find(UIA_TabItemControlTypeId, "General").unwrap()));
            assert!(find(UIA_TextControlTypeId, "Capturing").is_some(), "the page's heading");
            hears("Capturing is chosen");
            assert_eq!(showing(), "Capturing");
            // The keyboard's place among the tabs is the one chosen, and a reader is told so.
            let takes_focus = |name: &str| find(UIA_TabItemControlTypeId, name).unwrap().CurrentIsKeyboardFocusable().unwrap().as_bool();
            assert!(takes_focus("Capturing") && !takes_focus("General"));

            // A switch reads its state and flips.
            let switch = read()
                .into_iter()
                .find(|(kind, _, part)| *kind == UIA_ButtonControlTypeId && part.CurrentLocalizedControlType().is_ok_and(|said| said == "toggle switch"))
                .map(|(_, name, _)| name)
                .expect("a switch");
            let state = |name: &str| {
                let part = find(UIA_ButtonControlTypeId, name).expect("the switch");
                part.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).expect("a switch flips").CurrentToggleState().unwrap() == ToggleState_On
            };
            let was = state(&switch);
            find(UIA_ButtonControlTypeId, &switch).unwrap().GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).unwrap().Toggle().unwrap();
            until("the switch to flip", &|| state(&switch) != was);
            hears(&format!("{switch} is {}", if was { "off" } else { "on" }));

            // A text box reads what's in it and takes something new.
            find(UIA_TabItemControlTypeId, "Saving").unwrap().GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId).unwrap().Select().unwrap();
            until("the Saving page", &|| find(UIA_EditControlTypeId, "File name").is_some());
            let value = || {
                let part = find(UIA_EditControlTypeId, "File name").expect("the box");
                part.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).expect("a box holds text").CurrentValue().unwrap().to_string()
            };
            assert_eq!(value(), Settings::default().file_name);
            let pattern: IUIAutomationValuePattern = find(UIA_EditControlTypeId, "File name").unwrap().GetCurrentPatternAs(UIA_ValuePatternId).unwrap();
            pattern.SetValue(&windows::core::BSTR::from("Shot {n}")).unwrap();
            until("the new file name", &|| value() == "Shot {n}");

            // What the window says of its own accord, such as "Saved", is passed on.
            speak.store(true, Ordering::Relaxed);
            hears("says Saved");
            uia.RemoveAllEventHandlers().unwrap();

            // A reader in a process of its own, which is what real ones are: Windows PowerShell,
            // with .NET's client. It reads the window's name and its tabs, and chooses one.
            let script = std::env::temp_dir().join(format!("prism-reader-{}.ps1", std::process::id()));
            let reads = format!(
                r#"$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$window = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{window})
$tab = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::TabItem)
$tabs = @($window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $tab))
$general = $tabs | Where-Object {{ $_.Current.Name -eq 'General' }}
$general.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
Write-Output ($window.Current.Name + '|' + (($tabs | ForEach-Object {{ $_.Current.Name }}) -join '|'))
"#,
                window = hwnd.0 as isize
            );
            std::fs::write(&script, reads).unwrap();
            let powershell = std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("where Windows is")).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
            let mut reader = {
                use std::os::windows::process::CommandExt;
                use std::process::{Command, Stdio};
                const NO_WINDOW: u32 = 0x0800_0000;
                Command::new(powershell)
                    .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                    .arg(&script)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .creation_flags(NO_WINDOW)
                    .spawn()
                    .expect("Windows PowerShell")
            };
            let started = Instant::now();
            while reader.try_wait().unwrap().is_none() {
                if started.elapsed() > Duration::from_secs(90) {
                    let _ = reader.kill();
                    panic!("the other process never finished reading the window");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let read_out = reader.wait_with_output().unwrap();
            let _ = std::fs::remove_file(&script);
            let (said, problems) = (String::from_utf8_lossy(&read_out.stdout), String::from_utf8_lossy(&read_out.stderr));
            assert_eq!(said.trim(), format!("Prism Settings|{}", TABS.join("|")), "{problems}");
            until("the General page, chosen from the other process", &|| find(UIA_TabItemControlTypeId, "General").is_some_and(|tab| chosen(&tab)));

            // And Close closes it.
            let kept = find(UIA_TabItemControlTypeId, "General").unwrap();
            let kept_choice: IUIAutomationSelectionItemPattern = kept.GetCurrentPatternAs(UIA_SelectionItemPatternId).unwrap();
            let close = find(UIA_ButtonControlTypeId, "Close").expect("a Close button");
            close.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).unwrap().Invoke().unwrap();
            until("the window to close", &|| !IsWindow(Some(hwnd)).as_bool());

            // What a reader still holds from the window says that it has gone, and no more.
            assert!(kept.CurrentName().is_err());
            assert!(kept_choice.Select().is_err());
            assert!(kept_choice.CurrentIsSelected().is_err());
            assert!(root.CurrentName().is_err());
        }
        window.join().expect("the window's thread");
    }
}
