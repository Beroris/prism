//! Settings: a sidebar of pages and grouped rows of real controls, the way System Settings is
//! laid out. The pages and most of the wording are the Windows app's.
//!
//! A change takes effect and is saved the moment it's made: there is no Apply. The Windows-only
//! settings (Replace Snipping Tool, Win+S, importing from other Windows tools) aren't here, and
//! nor is checking for updates, which the Mac app doesn't do yet.

use super::app::{self, Applied, Saved};
use super::ui::{self, Heard, Listens, Page, RecorderButton, Row, rect};
use super::util::{APP_NAME, ns};
use super::{capture, hotkey, system, toast, util};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSControl, NSControlStateValueOff, NSControlTextEditingDelegate, NSControlStateValueOn, NSImage, NSImageView, NSPopUpButton,
    NSScrollView, NSSegmentSwitchTracking, NSSegmentedControl, NSSwitch, NSTableCellView, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate,
    NSTableViewStyle, NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
    NSWindowTitleVisibility,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSArray, NSIndexSet, NSNotification, NSObject, NSObjectProtocol, NSString};
use prism_core::doc::{Tool, ToolKeys, WIDTHS};
use prism_core::settings::{Accent, EnterAction, FinishKey, PopupPosition, QuickFinish, Settings, Smoothing, ToolbarPlace};
use prism_core::{Rgba, naming};
use std::cell::{Cell, RefCell};

const PAGES: [(&str, &str); 4] = [("General", "gearshape"), ("Shortcuts", "keyboard"), ("Capturing", "viewfinder"), ("Saving", "square.and.arrow.down")];

// Sizes, in points.
const WIDTH: f64 = 800.0;
const HEIGHT: f64 = 580.0;
const SIDEBAR_W: f64 = 200.0;
/// The strip at the top that the window's close and minimize buttons sit in.
const TITLEBAR_H: f64 = 38.0;

// Which control is which. A control carries one of these as its tag.
const AUTOSTART: isize = 1;
const ACCENT: isize = 2;
const PERMISSION: isize = 3;
const SHOW_FILE: isize = 4;
const LOGIN_ITEMS: isize = 5;
const LIVE: isize = 10;
const MAGNIFIER: isize = 11;
const POINTER: isize = 12;
const QUICK: isize = 13;
const AUTO_TOOL: isize = 14;
const TOOLBAR: isize = 15;
const FINISH_KEY: isize = 16;
const ENTER: isize = 17;
const SAVE_COPIES: isize = 18;
const START_COLOR: isize = 19;
const START_WIDTH: isize = 20;
const SMOOTHING: isize = 21;
const FOLDER: isize = 30;
const CHOOSE: isize = 31;
const SHOW_FOLDER: isize = 32;
const FILE_NAME: isize = 33;
/// The three buttons that add a placeholder to the file name follow from here.
const CHIP: isize = 34;
const NOTIFY: isize = 37;
const POPUP_AT: isize = 38;
const RESET_LETTERS: isize = 50;

const SHORTCUTS: [(&str, &str); 5] = [
    ("Capture a region", "Drag to select, or click a window."),
    ("Capture the screen", "The whole screen under the pointer, straight away."),
    ("Copy text from the screen", "Select a region and the text in it is copied."),
    ("Capture the last region again", "The same part of the screen as last time, copied or saved straight away."),
    ("Mark up the last region again", "The same part of the screen as last time, chosen and ready to draw on."),
];
const RECORDING_NOTE: &str = "Press the keys you want, or Esc to leave it as it was.";
const SHORTCUTS_NOTE: &str = "Click a shortcut and press new keys. While it listens, Delete puts back the default and Forward Delete (fn-Delete) turns it off.";
const TOOLS_NOTE: &str = "Click a letter, then press another. Giving a tool a letter another tool has swaps them. C, F and O are kept for the colour picker, the whole screen and copying text.";

const QUICK_CHOICES: [(&str, QuickFinish); 5] =
    [("Off", QuickFinish::Off), ("Shift", QuickFinish::Shift), ("Command", QuickFinish::Ctrl), ("Option", QuickFinish::Alt), ("Always", QuickFinish::Always)];
const FINISH_KEYS: [(&str, FinishKey); 3] = [("Return", FinishKey::Enter), ("Esc", FinishKey::Escape), ("Both", FinishKey::Both)];
const ENTER_CHOICES: [(&str, EnterAction); 3] = [("Copy", EnterAction::Copy), ("Save", EnterAction::Save), ("Both", EnterAction::CopyAndSave)];
const SMOOTHING_CHOICES: [(&str, Smoothing); 4] = [("Off", Smoothing::Off), ("Light", Smoothing::Light), ("Medium", Smoothing::Medium), ("Strong", Smoothing::Strong)];
const TOOLBAR_PLACES: [(&str, &str, ToolbarPlace); 8] = [
    ("Above, left", "Above the region, at its left end.", ToolbarPlace::AboveLeft),
    ("Above, centre", "Above the region, in the middle.", ToolbarPlace::AboveCenter),
    ("Above, right", "Above the region, at its right end.", ToolbarPlace::AboveRight),
    ("Left side", "Standing up along the region's left side.", ToolbarPlace::Left),
    ("Right side", "Standing up along the region's right side.", ToolbarPlace::Right),
    ("Below, left", "Below the region, at its left end.", ToolbarPlace::BelowLeft),
    ("Below, centre", "Below the region, in the middle.", ToolbarPlace::BelowCenter),
    ("Below, right", "Below the region, at its right end.", ToolbarPlace::BelowRight),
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

// Descriptions that change with the choice. Rows make room for the longest, so they keep
// their height as the choice changes.

fn quick_desc(i: usize) -> String {
    match QUICK_CHOICES[i.min(QUICK_CHOICES.len() - 1)] {
        (_, QuickFinish::Off) => "The toolbar always opens, ready to mark up.".to_string(),
        (_, QuickFinish::Always) => "Every capture finishes the moment it\u{2019}s chosen, with no marking up.".to_string(),
        (key, _) => format!("Hold {key} as you let go of the mouse to finish at once, without the toolbar."),
    }
}

/// The tool a "Pick up a tool" choice means: the first choice, Select, is "none".
fn auto_tool_of(choice: usize) -> Option<Tool> {
    Tool::ALL.get(choice).copied().filter(|t| *t != Tool::Select)
}

fn tool_desc(i: usize) -> String {
    match auto_tool_of(i) {
        None => "None: Select and move is in hand, and drawing tools wait on the toolbar.".to_string(),
        Some(tool) => format!("{}, as soon as a region is chosen. Dragging outside the region chooses a new one.", tool.label()),
    }
}

fn finish_desc(i: usize) -> String {
    match FINISH_KEYS[i.min(FINISH_KEYS.len() - 1)].1 {
        FinishKey::Enter => "Esc cancels. Double-clicking the region finishes too.",
        FinishKey::Escape => "Return does nothing, and the toolbar\u{2019}s close button cancels.",
        FinishKey::Both => "Either key finishes, and the toolbar\u{2019}s close button cancels.",
    }
    .to_string()
}

fn enter_desc(i: usize) -> String {
    let does = match ENTER_CHOICES[i.min(ENTER_CHOICES.len() - 1)].1 {
        EnterAction::Copy => "Copy to the clipboard.",
        EnterAction::Save => "Save to your folder.",
        EnterAction::CopyAndSave => "Copy and save.",
    };
    format!("{does} \u{2318}C always copies, and \u{2318}S always saves.")
}

fn smoothing_desc(i: usize) -> String {
    match SMOOTHING_CHOICES[i.min(SMOOTHING_CHOICES.len() - 1)].1 {
        Smoothing::Off => "Draw and the highlighter follow the pointer exactly, wobbles and all.",
        Smoothing::Light => "Takes the jitter out of Draw and the highlighter, and leaves the rest as you drew it.",
        Smoothing::Medium => "Irons out the wobble of a light mouse or a trackpad in Draw and the highlighter.",
        Smoothing::Strong => "The smoothest lines. Small loops and sharp corners come out a little rounder.",
    }
    .to_string()
}

fn toolbar_desc(i: usize) -> String {
    format!("{} If there\u{2019}s no room there, it moves to the other side.", TOOLBAR_PLACES[i.min(TOOLBAR_PLACES.len() - 1)].1)
}

fn where_desc(i: usize) -> String {
    format!("{}, on the screen you captured. Problems with {APP_NAME} show here even with popups off.", POPUP_POSITIONS[i.min(POPUP_POSITIONS.len() - 1)].0)
}

fn accent_desc(i: usize) -> String {
    if i == 0 { "The accent colour you chose in System Settings, under Appearance.".to_string() } else { format!("{APP_NAME}\u{2019}s own violet, from its icon.") }
}

/// The colours a capture can start with, after "Last used": the palette, and the chosen one if
/// it isn't in it.
fn color_choices(settings: &Settings) -> Vec<Rgba> {
    let mut colors: Vec<Rgba> = settings.palette.iter().take(8).copied().collect();
    if let Some(c) = settings.start_color.filter(|c| !colors.contains(c)) {
        colors.push(c);
    }
    colors
}

/// The sizes a capture can start with, after "Last used": the toolbar's steps, and the chosen
/// one if it isn't among them.
fn width_choices(settings: &Settings) -> Vec<f32> {
    let mut widths = WIDTHS.to_vec();
    if let Some(w) = settings.start_width.filter(|w| !widths.iter().any(|x| (x - w).abs() < 0.01)) {
        widths.push(w);
        widths.sort_by(f32::total_cmp);
    }
    widths
}

fn color_name(c: Rgba) -> String {
    const NAMES: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Blue", "Purple", "Black", "White"];
    match Rgba::DEFAULT_PALETTE.iter().position(|x| *x == c) {
        Some(i) => NAMES[i].to_string(),
        None => c.to_hex(),
    }
}

fn color_desc(settings: &Settings, i: usize) -> String {
    match i.checked_sub(1).and_then(|i| color_choices(settings).get(i).copied()) {
        None => "Each capture starts with the colour you drew with last.".to_string(),
        Some(c) => format!("Each capture starts in {}. Keys 1 to 8 still change it as you draw.", color_name(c).to_lowercase()),
    }
}

fn width_desc(settings: &Settings, i: usize) -> String {
    match i.checked_sub(1).and_then(|i| width_choices(settings).get(i).copied()) {
        None => "Each capture starts with the size you drew with last.".to_string(),
        Some(w) => format!("Each capture starts at size {}. Scrolling still changes it as you draw.", w as i32),
    }
}

/// What the next file will be called.
fn example_name(settings: &Settings) -> String {
    let pattern = if settings.file_name.trim().is_empty() { Settings::default().file_name } else { settings.file_name.clone() };
    format!("{}.png", naming::format_name(&pattern, util::now_stamp(), 1920, 1080))
}

fn file_name_about(settings: &Settings) -> String {
    format!("The date, time and size fill in when you save. The next one: {}", example_name(settings))
}

fn folder_about() -> String {
    format!("Left empty, captures go where macOS saves its own screenshots: {}.", util::tilde(&util::default_save_dir()))
}

fn permission_about() -> String {
    if capture::has_permission() {
        format!("Allowed. {APP_NAME} can capture the screen.")
    } else {
        format!("Not allowed yet. {APP_NAME} can\u{2019}t capture anything until you turn it on in System Settings, under Privacy & Security, Screen Recording.")
    }
}

fn autostart_about(state: system::Autostart) -> String {
    match state {
        system::Autostart::Unavailable => format!("This copy of {APP_NAME} isn\u{2019}t running as an app, so it can\u{2019}t be a login item. Open {APP_NAME}.app to use this."),
        system::Autostart::NeedsApproval => "Waiting for you to allow it in System Settings, under General, Login Items.".to_string(),
        _ => "It waits quietly in the menu bar.".to_string(),
    }
}

/// The default for each shortcut, in the order they're listed.
fn default_shortcut(slot: usize) -> String {
    hotkey::DEFAULTS[slot.min(hotkey::DEFAULTS.len() - 1)].to_string()
}

fn shortcut_of(settings: &Settings, slot: usize) -> String {
    let h = &settings.hotkeys;
    [&h.region, &h.screen, &h.text, &h.last, &h.last_markup][slot.min(4)].clone()
}

fn set_shortcut(settings: &mut Settings, slot: usize, keys: &str) {
    let h = &mut settings.hotkeys;
    *[&mut h.region, &mut h.screen, &mut h.text, &mut h.last, &mut h.last_markup][slot.min(4)] = keys.to_string();
}

struct State {
    window: RefCell<Option<Retained<NSWindow>>>,
    table: RefCell<Option<Retained<NSTableView>>>,
    pane: RefCell<Option<Retained<NSScrollView>>>,
    /// The line at the foot of the window that says when a change couldn't be saved.
    status: RefCell<Option<Retained<NSTextField>>>,
    page: Cell<usize>,
    /// The page's descriptions that change with a choice, by the control they describe.
    abouts: RefCell<Vec<ui::About>>,
    recorders: RefCell<Vec<Retained<RecorderButton>>>,
    letters: RefCell<Vec<Retained<RecorderButton>>>,
    /// What's wrong with each shortcut, if anything: said in place of its description.
    notes: RefCell<[Option<String>; 5]>,
    folder: RefCell<Option<Retained<NSTextField>>>,
    file_name: RefCell<Option<Retained<NSTextField>>>,
    /// What the two hold that's saved already. They report when they're clicked away from, typed
    /// in or not, and only what was typed is a change.
    held: RefCell<[String; 2]>,
}

thread_local! {
    static OPEN: RefCell<Option<Retained<Controller>>> = const { RefCell::new(None) };
}

define_class!(
    // The window's one controller: its controls report to it, and it's what the sidebar's
    // table asks for its rows.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PrismSettingsController"]
    #[ivars = State]
    struct Controller;

    impl Controller {
        #[unsafe(method(act:))]
        fn act(&self, sender: &NSControl) {
            super::crash::guarded(|| self.changed(sender));
        }
    }

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSTableViewDataSource for Controller {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> isize {
            PAGES.len() as isize
        }
    }

    // A table's delegate is, by its type, also one for editing text in its cells. There's none here.
    unsafe impl NSControlTextEditingDelegate for Controller {}

    unsafe impl NSTableViewDelegate for Controller {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(&self, _table: &NSTableView, _column: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
            let mtm = self.mtm();
            let (name, symbol) = PAGES[(row.max(0) as usize).min(PAGES.len() - 1)];
            let cell = NSTableCellView::initWithFrame(NSTableCellView::alloc(mtm), rect(0.0, 0.0, SIDEBAR_W - 32.0, 30.0));
            let text = ui::label(mtm, name, 13.0, 500, &NSColor::labelColor());
            text.setFrame(rect(30.0, 6.0, SIDEBAR_W - 70.0, 18.0));
            cell.addSubview(&text);
            unsafe { cell.setTextField(Some(&text)) };
            if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(symbol), None) {
                let icon = NSImageView::imageViewWithImage(&image, mtm);
                icon.setFrame(rect(4.0, 6.0, 20.0, 18.0));
                icon.setContentTintColor(Some(&NSColor::controlAccentColor()));
                cell.addSubview(&icon);
                unsafe { cell.setImageView(Some(&icon)) };
            }
            Some(Retained::into_super(cell))
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _note: &NSNotification) {
            let row = self.ivars().table.borrow().as_ref().map_or(-1, |table| table.selectedRow());
            if row >= 0 && row as usize != self.ivars().page.get() {
                super::crash::guarded(|| self.show_page(row as usize));
            }
        }
    }

    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            // A folder or a file name still being typed counts, as it does when clicked away from.
            self.finish_typing();
            // A shortcut that was being recorded is let go of, and Prism's own are taken back.
            app::pause_shortcuts(false);
            // The window is in the middle of closing: it's let go of once that's done.
            let gone = OPEN.with(|open| open.borrow_mut().take());
            util::later(move || drop(gone));
        }
    }
);

fn state_of(on: bool) -> isize {
    if on { NSControlStateValueOn } else { NSControlStateValueOff }
}

impl Controller {
    fn target(&self) -> &AnyObject {
        self
    }

    fn switch(&self, tag: isize, on: bool) -> Retained<NSSwitch> {
        let switch = NSSwitch::initWithFrame(NSSwitch::alloc(self.mtm()), rect(0.0, 0.0, 40.0, 22.0));
        switch.setControlSize(objc2_app_kit::NSControlSize::Small);
        switch.sizeToFit();
        switch.setState(state_of(on));
        switch.setTag(tag);
        unsafe {
            switch.setTarget(Some(self.target()));
            switch.setAction(Some(sel!(act:)));
        }
        switch
    }

    fn popup(&self, tag: isize, titles: &[String], chosen: usize, width: f64) -> Retained<NSPopUpButton> {
        let popup = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(self.mtm()), rect(0.0, 0.0, width, 26.0), false);
        for title in titles {
            popup.addItemWithTitle(&ns(title));
        }
        popup.selectItemAtIndex(chosen.min(titles.len().saturating_sub(1)) as isize);
        ui::geist(&popup);
        popup.setTag(tag);
        unsafe {
            popup.setTarget(Some(self.target()));
            popup.setAction(Some(sel!(act:)));
        }
        let height = popup.fittingSize().height.max(22.0);
        popup.setFrameSize(CGSize { width, height });
        popup
    }

    fn segments(&self, tag: isize, titles: &[&str], chosen: usize) -> Retained<NSSegmentedControl> {
        let labels: Vec<Retained<NSString>> = titles.iter().map(|t| ns(t)).collect();
        let control = unsafe { NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(&NSArray::from_retained_slice(&labels), NSSegmentSwitchTracking::SelectOne, Some(self.target()), Some(sel!(act:)), self.mtm()) };
        ui::geist(&control);
        control.setSelectedSegment(chosen as isize);
        control.setTag(tag);
        control.sizeToFit();
        control
    }

    fn field(&self, tag: isize, text: &str, placeholder: &str) -> Retained<NSTextField> {
        let field = NSTextField::textFieldWithString(&ns(text), self.mtm());
        field.setPlaceholderString(Some(&ns(placeholder)));
        ui::geist(&field);
        field.setTag(tag);
        unsafe {
            field.setTarget(Some(self.target()));
            field.setAction(Some(sel!(act:)));
        }
        // Clicking or tabbing away counts, as well as Return.
        if let Some(cell) = field.cell() {
            cell.setSendsActionOnEndEditing(true);
            cell.setUsesSingleLineMode(true);
            cell.setScrollable(true);
        }
        field.setFrameSize(CGSize { width: 200.0, height: 24.0 });
        field
    }

    fn button(&self, tag: isize, title: &str) -> Retained<objc2_app_kit::NSButton> {
        ui::button(self.mtm(), title, self.target(), sel!(act:), tag)
    }

    /// Change the description that goes with the control tagged `tag`.
    fn describe(&self, tag: isize, text: &str) {
        ui::describe(&self.ivars().abouts.borrow(), tag, text);
    }

    /// Say, at the foot of the window, how saving a change went. Nothing when it went well.
    fn report(&self, applied: &Applied) {
        let says = match applied.saved {
            Saved::Yes => "",
            Saved::FileHasError => "Not saved: the settings file has an error",
            Saved::CouldNotRead => "Not saved: couldn\u{2019}t read the settings file",
            Saved::CouldNotWrite => "Not saved: couldn\u{2019}t write the settings file",
        };
        if let Some(status) = self.ivars().status.borrow().as_ref() {
            status.setStringValue(&ns(says));
            status.setHidden(says.is_empty());
        }
    }

    fn change(&self, change: impl FnOnce(&mut Settings)) -> Settings {
        let applied = app::update_settings(change);
        self.report(&applied);
        app::settings_snapshot().unwrap_or_else(app::mac_defaults)
    }

    fn general(&self, page: &mut Page, s: &Settings) {
        let autostart = system::autostart();
        let switch = self.switch(AUTOSTART, autostart == system::Autostart::On);
        switch.setEnabled(autostart != system::Autostart::Unavailable);
        let mut rows = vec![Row::new(&format!("Start {APP_NAME} when I sign in"), &autostart_about(autostart)).with(&switch).tagged(AUTOSTART, autostart_about(system::Autostart::Unavailable))];
        if autostart == system::Autostart::NeedsApproval {
            rows.push(Row::new("Login Items", "macOS asks you to allow apps that start by themselves.").with(&self.button(LOGIN_ITEMS, "Open Login Items\u{2026}")));
        }
        page.group("Startup", rows);

        let accent = usize::from(s.accent == Accent::Violet);
        page.group(
            "Appearance",
            vec![Row::new("Accent colour", &accent_desc(accent)).with(&self.segments(ACCENT, &["System", "Violet"], accent)).tagged(ACCENT, accent_desc(0))],
        );

        let allowed = capture::has_permission();
        let mut permission = Row::new("Screen Recording", &permission_about()).tagged(PERMISSION, permission_about());
        if !allowed {
            permission = permission.with(&self.button(PERMISSION, "Open System Settings\u{2026}"));
        }
        page.group("Permissions", vec![permission]);

        page.group(
            "About",
            vec![
                Row::new(
                    &format!("{APP_NAME} {}", env!("CARGO_PKG_VERSION")),
                    &format!("Settings are kept in {}. This version doesn\u{2019}t check for updates: new ones are on GitHub.", util::tilde(&util::data_dir_path())),
                )
                .with(&self.button(SHOW_FILE, "Show in Finder")),
            ],
        );
    }

    fn shortcuts(&self, page: &mut Page, s: &Settings) {
        let mut rows = Vec::new();
        let mut recorders = Vec::new();
        for (slot, (name, about)) in SHORTCUTS.iter().enumerate() {
            let this = self.retain();
            let recorder = RecorderButton::new(self.mtm(), Listens::Shortcut, slot, 140.0, move |slot, heard| this.heard_shortcut(slot, heard));
            recorder.show(&shortcut_of(s, slot));
            let note = self.ivars().notes.borrow()[slot].clone();
            // Room for the longest thing a shortcut's row ever says: that macOS has the keys.
            let longest = "\u{2303}\u{2325}\u{21E7}\u{2318}F12 is one of macOS\u{2019}s own shortcuts, which comes first. Choose another, or turn that one off in System Settings.";
            rows.push(Row::new(name, note.as_deref().unwrap_or(about)).with(&recorder).tagged(100 + slot as isize, longest.to_string()));
            recorders.push(recorder);
        }
        page.group("Capture keys", rows);
        *self.ivars().recorders.borrow_mut() = recorders;
        page.space(-12.0);
        page.note(SHORTCUTS_NOTE);
        page.space(16.0);

        let mut rows = Vec::new();
        let mut letters = Vec::new();
        for (i, tool) in Tool::ALL.iter().enumerate() {
            let this = self.retain();
            let recorder = RecorderButton::new(self.mtm(), Listens::Letter, i, 56.0, move |slot, heard| this.heard_letter(slot, heard));
            recorder.show(&s.tool_keys.key(*tool).to_string());
            rows.push(Row::new(tool.label(), "").with(&recorder));
            letters.push(recorder);
        }
        rows.push(Row::new("Every tool\u{2019}s own letter", "As they were when Prism was new.").with(&self.button(RESET_LETTERS, "Reset to Defaults")).tagged(RESET_LETTERS, "Tools take a letter from A to Z. Try another. C, F and O are kept for other things.".to_string()));
        page.group("Tool letters", rows);
        *self.ivars().letters.borrow_mut() = letters;
        page.space(-12.0);
        page.note(TOOLS_NOTE);
    }

    fn capturing(&self, page: &mut Page, s: &Settings) {
        page.group(
            "While you select",
            vec![
                Row::new(
                    "Keep the screen live while you select",
                    "Videos and animations keep playing, and the screen is captured as you let go. Off, it freezes the moment you press the shortcut.",
                )
                .with(&self.switch(LIVE, s.live_capture)),
                Row::new("Show the magnifier", "A close-up of the pixels under the pointer, with their colour. Press C to copy the colour.").with(&self.switch(MAGNIFIER, s.magnifier)),
                Row::new("Include the mouse pointer", "In region and screen captures.").with(&self.switch(POINTER, s.capture_cursor)),
            ],
        );

        let longest = |count: usize, of: &dyn Fn(usize) -> String| (0..count).map(of).max_by_key(String::len).unwrap_or_default();
        let quick = QUICK_CHOICES.iter().position(|(_, q)| *q == s.quick_finish).unwrap_or(0);
        let tool = s.auto_tool.and_then(|t| Tool::ALL.iter().position(|x| *x == t)).unwrap_or(0);
        let tools: Vec<String> = Tool::ALL.iter().map(|t| if *t == Tool::Select { "None".to_string() } else { t.label().to_string() }).collect();
        let place = TOOLBAR_PLACES.iter().position(|(_, _, p)| *p == s.toolbar_place).unwrap_or(7);
        page.group(
            "After you select",
            vec![
                Row::new("Finish straight away", &quick_desc(quick))
                    .with(&self.popup(QUICK, &QUICK_CHOICES.map(|(name, _)| name.to_string()), quick, 130.0))
                    .tagged(QUICK, longest(QUICK_CHOICES.len(), &quick_desc)),
                Row::new("Pick up a tool", &tool_desc(tool)).with(&self.popup(AUTO_TOOL, &tools, tool, 160.0)).tagged(AUTO_TOOL, longest(Tool::ALL.len(), &tool_desc)),
                Row::new("Where the toolbar goes", &toolbar_desc(place))
                    .with(&self.popup(TOOLBAR, &TOOLBAR_PLACES.map(|(name, _, _)| name.to_string()), place, 160.0))
                    .tagged(TOOLBAR, longest(TOOLBAR_PLACES.len(), &toolbar_desc)),
            ],
        );

        let finish = FINISH_KEYS.iter().position(|(_, k)| *k == s.finish_key).unwrap_or(0);
        let enter = ENTER_CHOICES.iter().position(|(_, a)| *a == s.enter_action).unwrap_or(0);
        page.group(
            "When you\u{2019}re done",
            vec![
                Row::new("Finish with", &finish_desc(finish)).with(&self.segments(FINISH_KEY, &FINISH_KEYS.map(|(n, _)| n), finish)).tagged(FINISH_KEY, longest(3, &finish_desc)),
                Row::new("Finishing does", &enter_desc(enter)).with(&self.segments(ENTER, &ENTER_CHOICES.map(|(n, _)| n), enter)).tagged(ENTER, longest(3, &enter_desc)),
                Row::new("Also save what you copy", "Copied captures go to your folder too, so nothing is lost.").with(&self.switch(SAVE_COPIES, s.save_copies)),
            ],
        );

        let colors = color_choices(s);
        let color = s.start_color.and_then(|c| colors.iter().position(|x| *x == c)).map_or(0, |i| i + 1);
        let color_names: Vec<String> = std::iter::once("Last used".to_string()).chain(colors.iter().map(|c| color_name(*c))).collect();
        let color_popup = self.popup(START_COLOR, &color_names, color, 140.0);
        // Each colour's own dot beside its name.
        for (i, c) in colors.iter().enumerate() {
            if let (Some(item), Some(dot)) = (color_popup.itemAtIndex(i as isize + 1), swatch(*c)) {
                item.setImage(Some(&dot));
            }
        }
        let widths = width_choices(s);
        let width = s.start_width.and_then(|w| widths.iter().position(|x| (*x - w).abs() < 0.01)).map_or(0, |i| i + 1);
        let width_names: Vec<String> = std::iter::once("Last used".to_string()).chain(widths.iter().map(|w| format!("Size {}", *w as i32))).collect();
        let smooth = SMOOTHING_CHOICES.iter().position(|(_, m)| *m == s.smoothing).unwrap_or(2);
        page.group(
            "Drawing",
            vec![
                Row::new("Start with this colour", &color_desc(s, color)).with(&color_popup).tagged(START_COLOR, color_desc(s, 1)),
                Row::new("Start with this size", &width_desc(s, width)).with(&self.popup(START_WIDTH, &width_names, width, 140.0)).tagged(START_WIDTH, width_desc(s, 1)),
                Row::new("Smooth freehand lines", &smoothing_desc(smooth))
                    .with(&self.segments(SMOOTHING, &SMOOTHING_CHOICES.map(|(n, _)| n), smooth))
                    .tagged(SMOOTHING, longest(4, &smoothing_desc)),
            ],
        );
    }

    fn saving(&self, page: &mut Page, s: &Settings) {
        let folder = self.field(FOLDER, &s.save_dir, &util::tilde(&util::default_save_dir()));
        let name = self.field(FILE_NAME, &s.file_name, &Settings::default().file_name);
        let chips: Vec<Retained<objc2_app_kit::NSButton>> = CHIPS.iter().enumerate().map(|(i, (label, _))| self.button(CHIP + i as isize, &format!("+ {label}"))).collect();
        for (chip, (label, _)) in chips.iter().zip(CHIPS) {
            use objc2_app_kit::NSAccessibility;
            chip.setAccessibilityLabel(Some(&ns(&format!("Add the {} to the file name", label.to_lowercase()))));
        }
        let choose = self.button(CHOOSE, "Choose\u{2026}");
        let show = self.button(SHOW_FOLDER, "Show in Finder");
        let name_row: Vec<&NSView> = std::iter::once::<&NSView>(&name).chain(chips.iter().map(|chip| -> &NSView { chip })).collect();
        page.group(
            "Where captures go",
            vec![
                Row::new("Folder", &folder_about()).under(&[&folder, &choose, &show]),
                Row::new("File name", &file_name_about(s)).under(&name_row).tagged(FILE_NAME, format!("{} and a little more room", file_name_about(s))),
            ],
        );
        *self.ivars().held.borrow_mut() = [s.save_dir.clone(), s.file_name.clone()];
        *self.ivars().folder.borrow_mut() = Some(folder);
        *self.ivars().file_name.borrow_mut() = Some(name);

        let at = POPUP_POSITIONS.iter().position(|(_, p)| *p == s.popup_position).unwrap_or(5);
        page.group(
            "Popups",
            vec![
                Row::new("Show a popup after copying or saving", "A small card with a thumbnail. Click it to show the file.").with(&self.switch(NOTIFY, s.notify)),
                Row::new("Where popups appear", &where_desc(at))
                    .with(&self.popup(POPUP_AT, &POPUP_POSITIONS.map(|(name, _)| name.to_string()), at, 150.0))
                    .tagged(POPUP_AT, where_desc(1)),
            ],
        );
    }

    /// Whether the folder or the file name has something typed in it that isn't saved yet.
    fn typing(&self) -> bool {
        let state = self.ivars();
        let held = state.held.borrow();
        [&state.folder, &state.file_name].iter().zip(held.iter()).any(|(field, held)| field.borrow().as_ref().is_some_and(|field| field.stringValue().to_string() != *held))
    }

    /// Click away from whatever is being typed in, which saves it if it changed.
    fn finish_typing(&self) {
        let window = self.ivars().window.borrow().clone();
        if let Some(window) = window {
            window.makeFirstResponder(None);
        }
    }

    /// Lay out page `index` afresh from the settings as they are now, and show it.
    fn show_page(&self, index: usize) {
        let state = self.ivars();
        let index = index.min(PAGES.len() - 1);
        state.page.set(index);
        let Some(pane) = state.pane.borrow().clone() else { return };
        let s = app::settings_snapshot().unwrap_or_else(app::mac_defaults);
        let mut page = Page::new(self.mtm(), WIDTH - SIDEBAR_W);
        // The scroll view already keeps clear of the title bar.
        page.space(8.0);
        page.heading(PAGES[index].0);
        match index {
            0 => self.general(&mut page, &s),
            1 => self.shortcuts(&mut page, &s),
            2 => self.capturing(&mut page, &s),
            _ => self.saving(&mut page, &s),
        }
        let (view, abouts) = page.finish();
        *state.abouts.borrow_mut() = abouts;
        pane.setDocumentView(Some(&view));
        if let Some(table) = state.table.borrow().as_ref()
            && table.selectedRow() != index as isize
        {
            table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(index), false);
        }
    }

    /// A control was used: make the change it stands for.
    fn changed(&self, sender: &NSControl) {
        let tag = sender.tag();
        let on = || sender.downcast_ref::<NSSwitch>().is_some_and(|s| s.state() == NSControlStateValueOn);
        let picked = || -> usize {
            if let Some(popup) = sender.downcast_ref::<NSPopUpButton>() {
                popup.indexOfSelectedItem().max(0) as usize
            } else if let Some(segments) = sender.downcast_ref::<NSSegmentedControl>() {
                segments.selectedSegment().max(0) as usize
            } else {
                0
            }
        };
        match tag {
            AUTOSTART => {
                let wanted = on();
                let problem = system::set_autostart(wanted).err();
                let now = system::autostart();
                if let Some(switch) = sender.downcast_ref::<NSSwitch>() {
                    switch.setState(state_of(now == system::Autostart::On || (wanted && now == system::Autostart::NeedsApproval)));
                }
                self.describe(AUTOSTART, &problem.map_or_else(|| autostart_about(now), |why| format!("Not changed: {why}")));
            }
            LOGIN_ITEMS => system::open_login_items(),
            ACCENT => {
                let i = picked();
                self.change(|s| s.accent = if i == 1 { Accent::Violet } else { Accent::Windows });
                self.describe(ACCENT, &accent_desc(i));
            }
            PERMISSION => super::welcome::open_permission(),
            SHOW_FILE => {
                let file = app::settings_path();
                util::reveal_in_finder(if file.exists() { &file } else { file.parent().unwrap_or(&file) });
            }
            LIVE => {
                let on = on();
                self.change(|s| s.live_capture = on);
            }
            MAGNIFIER => {
                let on = on();
                self.change(|s| s.magnifier = on);
            }
            POINTER => {
                let on = on();
                self.change(|s| s.capture_cursor = on);
            }
            SAVE_COPIES => {
                let on = on();
                self.change(|s| s.save_copies = on);
            }
            NOTIFY => {
                let on = on();
                self.change(|s| s.notify = on);
            }
            QUICK => {
                let i = picked().min(QUICK_CHOICES.len() - 1);
                self.change(|s| s.quick_finish = QUICK_CHOICES[i].1);
                self.describe(QUICK, &quick_desc(i));
            }
            AUTO_TOOL => {
                let i = picked();
                self.change(|s| s.auto_tool = auto_tool_of(i));
                self.describe(AUTO_TOOL, &tool_desc(i));
            }
            TOOLBAR => {
                let i = picked().min(TOOLBAR_PLACES.len() - 1);
                self.change(|s| s.toolbar_place = TOOLBAR_PLACES[i].2);
                self.describe(TOOLBAR, &toolbar_desc(i));
            }
            FINISH_KEY => {
                let i = picked().min(FINISH_KEYS.len() - 1);
                self.change(|s| s.finish_key = FINISH_KEYS[i].1);
                self.describe(FINISH_KEY, &finish_desc(i));
            }
            ENTER => {
                let i = picked().min(ENTER_CHOICES.len() - 1);
                self.change(|s| s.enter_action = ENTER_CHOICES[i].1);
                self.describe(ENTER, &enter_desc(i));
            }
            SMOOTHING => {
                let i = picked().min(SMOOTHING_CHOICES.len() - 1);
                self.change(|s| s.smoothing = SMOOTHING_CHOICES[i].1);
                self.describe(SMOOTHING, &smoothing_desc(i));
            }
            START_COLOR => {
                let i = picked();
                let s = self.change(|s| s.start_color = i.checked_sub(1).and_then(|i| color_choices(s).get(i).copied()));
                self.describe(START_COLOR, &color_desc(&s, i));
            }
            START_WIDTH => {
                let i = picked();
                let s = self.change(|s| s.start_width = i.checked_sub(1).and_then(|i| width_choices(s).get(i).copied()));
                self.describe(START_WIDTH, &width_desc(&s, i));
            }
            POPUP_AT => {
                let i = picked().min(POPUP_POSITIONS.len() - 1);
                self.change(|s| s.popup_position = POPUP_POSITIONS[i].1);
                self.describe(POPUP_AT, &where_desc(i));
                // One to look at, where they'll be from now on.
                toast::show("Popups appear here", "Like this one, after you copy or save.", None, None, toast::Click::None);
            }
            FOLDER => {
                let typed = sender.stringValue().to_string();
                if typed == std::mem::replace(&mut self.ivars().held.borrow_mut()[0], typed.clone()) {
                    return;
                }
                self.change(|s| s.save_dir = typed.trim().to_string());
            }
            CHOOSE => {
                if let Some(dir) = system::pick_folder(&app::current_save_dir()) {
                    let shown = util::tilde(&dir);
                    self.change(|s| s.save_dir = shown.clone());
                    self.ivars().held.borrow_mut()[0] = shown.clone();
                    if let Some(field) = self.ivars().folder.borrow().as_ref() {
                        field.setStringValue(&ns(&shown));
                    }
                }
            }
            SHOW_FOLDER => app::open_save_folder(),
            FILE_NAME => {
                let typed = sender.stringValue().to_string();
                if typed == std::mem::replace(&mut self.ivars().held.borrow_mut()[1], typed.clone()) {
                    return;
                }
                let s = self.change(|s| s.file_name = if typed.trim().is_empty() { Settings::default().file_name } else { typed.trim().to_string() });
                self.describe(FILE_NAME, &file_name_about(&s));
            }
            tag if (CHIP..CHIP + CHIPS.len() as isize).contains(&tag) => {
                let placeholder = CHIPS[(tag - CHIP) as usize].1;
                let Some(field) = self.ivars().file_name.borrow().clone() else { return };
                let now = field.stringValue().to_string();
                let with = if now.trim().is_empty() { placeholder.to_string() } else { format!("{} {placeholder}", now.trim_end()) };
                field.setStringValue(&ns(&with));
                self.ivars().held.borrow_mut()[1] = with.clone();
                let s = self.change(|s| s.file_name = with.clone());
                self.describe(FILE_NAME, &file_name_about(&s));
            }
            RESET_LETTERS => {
                let s = self.change(|s| s.tool_keys = ToolKeys::default());
                self.show_letters(&s);
                self.describe(RESET_LETTERS, "As they were when Prism was new.");
            }
            _ => {}
        }
    }

    fn show_letters(&self, s: &Settings) {
        for (recorder, tool) in self.ivars().letters.borrow().iter().zip(Tool::ALL) {
            recorder.show(&s.tool_keys.key(tool).to_string());
        }
    }

    /// A shortcut's recorder heard something.
    fn heard_shortcut(&self, slot: usize, heard: Heard) {
        let about = SHORTCUTS[slot.min(4)].1;
        let tag = 100 + slot as isize;
        let set = |keys: String| {
            let before = app::settings_snapshot().unwrap_or_else(app::mac_defaults);
            // The same keys can't start two things.
            if let Some(other) = (0..5).find(|other| *other != slot && !keys.is_empty() && hotkey::same(&shortcut_of(&before, *other), &keys)) {
                self.ivars().notes.borrow_mut()[slot] = None;
                self.describe(tag, &format!("{} is already the shortcut for \u{201C}{}\u{201D}. It was left as it was.", hotkey::pretty(&keys), SHORTCUTS[other].0));
                return;
            }
            let applied = app::update_settings(|s| set_shortcut(s, slot, &keys));
            self.report(&applied);
            let problem = applied.hotkey_problems.iter().find(|(at, _)| *at == slot).map(|(_, why)| why.clone());
            self.describe(tag, problem.as_deref().unwrap_or(about));
            self.ivars().notes.borrow_mut()[slot] = problem;
            if let Some(recorder) = self.ivars().recorders.borrow().get(slot) {
                recorder.show(&keys);
            }
        };
        match heard {
            Heard::Began => {
                // Prism's own shortcuts are let go while one is recorded, or pressing one here
                // would start a capture.
                app::pause_shortcuts(true);
                self.describe(tag, RECORDING_NOTE);
                return;
            }
            Heard::Refused(why) => {
                self.describe(tag, &why);
                return;
            }
            Heard::Cancelled => {
                let note = self.ivars().notes.borrow()[slot].clone();
                self.describe(tag, note.as_deref().unwrap_or(about));
            }
            Heard::Shortcut(keys) => {
                app::pause_shortcuts(false);
                set(keys);
                return;
            }
            Heard::Default => {
                app::pause_shortcuts(false);
                set(default_shortcut(slot));
                return;
            }
            Heard::Off => {
                app::pause_shortcuts(false);
                set(String::new());
                return;
            }
            Heard::Letter(_) => {}
        }
        app::pause_shortcuts(false);
    }

    /// A tool letter's recorder heard something.
    fn heard_letter(&self, slot: usize, heard: Heard) {
        let Some(tool) = Tool::ALL.get(slot).copied() else { return };
        let letter = match heard {
            Heard::Letter(c) => c,
            Heard::Default => tool.default_key(),
            Heard::Refused(why) => return self.describe(RESET_LETTERS, &why),
            Heard::Began => return self.describe(RESET_LETTERS, "Press a letter for this tool. Esc cancels and Delete puts back its default."),
            _ => return self.describe(RESET_LETTERS, "As they were when Prism was new."),
        };
        if !ToolKeys::usable(letter) {
            self.describe(RESET_LETTERS, "C, F and O are kept for the colour picker, the whole screen and copying text. Try another.");
            return;
        }
        let s = self.change(|s| {
            s.tool_keys.set(tool, letter);
        });
        self.show_letters(&s);
        self.describe(RESET_LETTERS, "As they were when Prism was new.");
    }
}

/// A small dot of a colour, to go beside its name in a menu.
fn swatch(c: Rgba) -> Option<Retained<NSImage>> {
    let size = 28;
    let mut pm = tiny_skia::Pixmap::new(size, size)?;
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(prism_core::render::paint_color(c));
    paint.anti_alias = true;
    let dot = tiny_skia::PathBuilder::from_circle(size as f32 / 2.0, size as f32 / 2.0, size as f32 / 2.0 - 2.0)?;
    pm.fill_path(&dot, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
    // A hairline round it, so white shows on a light menu and black on a dark one.
    let mut edge = tiny_skia::Paint::default();
    edge.set_color(tiny_skia::Color::from_rgba8(128, 128, 128, 150));
    edge.anti_alias = true;
    pm.stroke_path(&dot, &edge, &tiny_skia::Stroke { width: 1.5, ..Default::default() }, tiny_skia::Transform::identity(), None);
    let image = prism_core::Image::from_bgra(size, size, pm.take())?;
    super::pixels::ns_image(&image, 2.0, false)
}

fn build(mtm: MainThreadMarker) -> Retained<Controller> {
    let state = State {
        window: RefCell::new(None),
        table: RefCell::new(None),
        pane: RefCell::new(None),
        status: RefCell::new(None),
        page: Cell::new(usize::MAX),
        abouts: RefCell::new(Vec::new()),
        recorders: RefCell::new(Vec::new()),
        letters: RefCell::new(Vec::new()),
        notes: RefCell::new([None, None, None, None, None]),
        folder: RefCell::new(None),
        file_name: RefCell::new(None),
        held: RefCell::default(),
    };
    let controller: Retained<Controller> = {
        let this = Controller::alloc(mtm).set_ivars(state);
        unsafe { msg_send![super(this), init] }
    };
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::FullSizeContentView;
    let window = unsafe { NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), rect(0.0, 0.0, WIDTH, HEIGHT), style, NSBackingStoreType::Buffered, false) };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&ns(&format!("{APP_NAME} Settings")));
    // The sidebar runs to the top of the window, as in System Settings, and the page says
    // its own name.
    window.setTitlebarAppearsTransparent(true);
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    let content = ui::flipped(mtm, rect(0.0, 0.0, WIDTH, HEIGHT));

    let sidebar = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), rect(0.0, 0.0, SIDEBAR_W, HEIGHT));
    sidebar.setMaterial(NSVisualEffectMaterial::Sidebar);
    sidebar.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), rect(0.0, 0.0, SIDEBAR_W, HEIGHT - TITLEBAR_H - 16.0));
    table.setStyle(NSTableViewStyle::SourceList);
    table.setHeaderView(None);
    table.setRowHeight(30.0);
    table.setBackgroundColor(&NSColor::clearColor());
    table.setAllowsEmptySelection(false);
    let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns("page"));
    column.setWidth(SIDEBAR_W - 32.0);
    table.addTableColumn(&column);
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(&*controller)));
        table.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    }
    use objc2_app_kit::NSAccessibility;
    table.setAccessibilityLabel(Some(&ns("Settings pages")));
    let list = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0.0, 0.0, SIDEBAR_W, HEIGHT - TITLEBAR_H - 16.0));
    list.setDrawsBackground(false);
    list.setDocumentView(Some(&table));
    // The sidebar's own view counts up from the bottom: the list sits under the title bar.
    sidebar.addSubview(&list);
    let version = ui::label(mtm, &format!("Version {}", env!("CARGO_PKG_VERSION")), 11.0, 400, &NSColor::tertiaryLabelColor());
    version.setFrame(rect(18.0, 12.0, SIDEBAR_W - 30.0, 14.0));
    sidebar.addSubview(&version);
    list.setFrame(rect(0.0, 34.0, SIDEBAR_W, HEIGHT - TITLEBAR_H - 16.0 - 18.0));
    content.addSubview(&sidebar);

    let pane = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(SIDEBAR_W, 0.0, WIDTH - SIDEBAR_W, HEIGHT));
    pane.setDrawsBackground(false);
    pane.setHasVerticalScroller(true);
    pane.setAutohidesScrollers(true);
    pane.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable | NSAutoresizingMaskOptions::ViewWidthSizable);
    content.addSubview(&pane);

    let status = ui::label(mtm, "", 11.5, 500, &NSColor::systemOrangeColor());
    status.setFrame(rect(SIDEBAR_W + ui::MARGIN + 14.0, HEIGHT - 26.0, WIDTH - SIDEBAR_W - 2.0 * ui::MARGIN, 16.0));
    status.setHidden(true);
    content.addSubview(&status);

    window.setContentView(Some(&content));
    window.center();
    let state = controller.ivars();
    *state.window.borrow_mut() = Some(window);
    *state.table.borrow_mut() = Some(table.clone());
    *state.pane.borrow_mut() = Some(pane);
    *state.status.borrow_mut() = Some(status);
    table.reloadData();
    controller
}

/// Open Settings, or bring it forward if it's open.
pub fn open() {
    open_at(None);
}

/// Open Settings at a page (0 to 3), or at the page it was on.
pub fn open_at(page: Option<usize>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let controller = OPEN.with(|open| open.borrow().clone()).unwrap_or_else(|| {
        let made = build(mtm);
        OPEN.with(|open| *open.borrow_mut() = Some(made.clone()));
        made
    });
    // The page is laid out afresh: what's being typed in it is saved first.
    controller.finish_typing();
    let was = controller.ivars().page.get();
    controller.show_page(page.unwrap_or(if was == usize::MAX { 0 } else { was }));
    // A menu-bar app is never in front by itself: it has to step forward to show a window.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    if let Some(window) = controller.ivars().window.borrow().as_ref() {
        window.makeKeyAndOrderFront(None);
    }
}

/// Lay the open page out again, after something outside the window changed what it shows:
/// Screen Recording being allowed, say.
pub fn refresh() {
    if let Some(controller) = OPEN.with(|open| open.borrow().clone()) {
        let page = controller.ivars().page.get();
        if page != usize::MAX && !controller.ivars().recorders.borrow().iter().chain(controller.ivars().letters.borrow().iter()).any(|r| r.is_listening()) {
            // Not while something is being typed, which would be lost. It's looked at again shortly.
            if controller.typing() {
                return util::after(1.0, refresh);
            }
            // A text box reports what it holds as it's taken away, and that's the old text by then.
            controller.finish_typing();
            controller.show_page(page);
        }
    }
}

/// Save what's being typed in Settings, if it's open.
pub fn finish_typing() {
    if let Some(controller) = OPEN.with(|open| open.borrow().clone()) {
        controller.finish_typing();
    }
}

/// The window's number, for checking what it shows.
pub fn window_number() -> Option<u32> {
    OPEN.with(|open| open.borrow().as_ref().and_then(|c| c.ivars().window.borrow().as_ref().map(|w| w.windowNumber() as u32)))
}

/// Use the control tagged `tag` on the open page as a click would, set to `choice` first: for
/// checking the window end to end from a script. Returns false if there's no such control.
pub fn press(tag: isize, choice: usize) -> bool {
    let Some(controller) = OPEN.with(|open| open.borrow().clone()) else { return false };
    let Some(pane) = controller.ivars().pane.borrow().clone() else { return false };
    let Some(page) = pane.documentView() else { return false };
    let Some(found) = page.viewWithTag(tag) else { return false };
    let Some(control) = found.downcast_ref::<NSControl>() else { return false };
    if let Some(switch) = control.downcast_ref::<NSSwitch>() {
        switch.setState(state_of(choice != 0));
    } else if let Some(popup) = control.downcast_ref::<NSPopUpButton>() {
        popup.selectItemAtIndex(choice as isize);
    } else if let Some(segments) = control.downcast_ref::<NSSegmentedControl>() {
        segments.setSelectedSegment(choice as isize);
    }
    controller.changed(control);
    true
}

/// Record `keys` for shortcut `slot` as its recorder would: for checking from a script.
pub fn record(slot: usize, keys: &str) {
    if let Some(controller) = OPEN.with(|open| open.borrow().clone()) {
        controller.heard_shortcut(slot, Heard::Began);
        controller.heard_shortcut(slot, Heard::Shortcut(keys.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_say_mac_things() {
        assert!(quick_desc(2).contains("Hold Command"));
        assert!(enter_desc(0).contains("\u{2318}C") && !enter_desc(0).contains("Ctrl"));
        assert!(finish_desc(1).starts_with("Return does nothing"));
        assert_eq!(tool_desc(0), "None: Select and move is in hand, and drawing tools wait on the toolbar.");
        assert!(tool_desc(5).starts_with("Draw, as soon as"));
        assert!(where_desc(5).starts_with("Bottom right, on the screen"));
    }

    #[test]
    fn every_setting_choice_is_listed_once() {
        assert_eq!(QUICK_CHOICES.map(|(_, q)| q), [QuickFinish::Off, QuickFinish::Shift, QuickFinish::Ctrl, QuickFinish::Alt, QuickFinish::Always]);
        let mut places: Vec<ToolbarPlace> = TOOLBAR_PLACES.iter().map(|(_, _, p)| *p).collect();
        places.dedup();
        assert_eq!(places.len(), 8);
        assert_eq!(POPUP_POSITIONS.len(), 6);
    }

    #[test]
    fn shortcuts_are_read_and_set_by_their_place_in_the_list() {
        let mut s = app::mac_defaults();
        for slot in 0..5 {
            assert_eq!(shortcut_of(&s, slot), default_shortcut(slot));
        }
        set_shortcut(&mut s, 3, "Cmd+Shift+9");
        assert_eq!(s.hotkeys.last, "Cmd+Shift+9");
        assert_eq!(s.hotkeys.last_markup, "Ctrl+Alt+Shift+O", "its neighbour is left alone");
    }

    #[test]
    fn a_starting_colour_or_size_outside_the_list_is_still_offered() {
        let mut s = app::mac_defaults();
        assert_eq!((color_choices(&s).len(), width_choices(&s).len()), (8, WIDTHS.len()));
        s.start_color = Some(Rgba::rgb(1, 2, 3));
        s.start_width = Some(5.0);
        assert_eq!(color_choices(&s).last(), Some(&Rgba::rgb(1, 2, 3)));
        assert!(width_choices(&s).contains(&5.0));
        assert_eq!(color_name(Rgba::RED), "Red");
        assert!(color_desc(&s, 1).contains("starts in red"));
        assert!(width_desc(&s, 0).contains("last"));
        assert!(example_name(&s).starts_with("Screenshot 20") && example_name(&s).ends_with(".png"));
    }
}
