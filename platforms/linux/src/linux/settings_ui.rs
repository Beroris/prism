//! Settings and the welcome, as windows with the desktop's own controls (GTK 4 and libadwaita).
//!
//! They run in a process of their own, which the resident one starts. GTK takes time to load
//! and memory to keep, and Prism spends nearly all its life waiting for a shortcut, so the
//! resident does without it. A change goes to the resident over its socket the moment it's
//! made, and the resident saves it and acts on it: there's no Save button, and only one
//! process ever writes the settings file.

use super::capture::Allowed;
use super::{app, autostart, capture, hotkey, ipc, look, notify, ocr, session, text, tray, util};
use adw::prelude::*;
use gtk::gdk;
use prism_core::doc::{RESERVED_KEYS, ToolKeys, WIDTHS};
use prism_core::settings::{Accent, EnterAction, FinishKey, Loaded, QuickFinish, Settings, Smoothing, ToolbarPlace};
use prism_core::{Rgba, Tool, naming};
use std::cell::RefCell;
use std::process::Child;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    General,
    Welcome,
    /// Where GNOME can ask whether Prism may take screenshots. See `capture::Allowed`.
    Allow,
}

impl Page {
    /// The hidden switch that shows this page.
    pub fn flag(self) -> &'static str {
        match self {
            Page::General => "--settings-ui",
            Page::Welcome => "--welcome-ui",
            Page::Allow => "--allow-ui",
        }
    }
}

// --- In the resident process --------------------------------------------------------------------

thread_local! {
    /// The processes started to show a window. Only the first of them stays: one started
    /// while a window is open hands its page to that one and exits.
    static SHOWN: RefCell<Vec<Child>> = const { RefCell::new(Vec::new()) };
}

/// Show Settings or the welcome, or bring it to the front if it's open. `token` is the leave
/// to come to the front that a launcher or a tray click gave.
pub fn open(page: Page, token: Option<String>) {
    let program = util::own_binary();
    let mut command = std::process::Command::new(&program);
    command.arg(page.flag());
    if let Some(token) = token {
        command.env("XDG_ACTIVATION_TOKEN", &token).env("DESKTOP_STARTUP_ID", &token);
    }
    match command.spawn() {
        Ok(child) => SHOWN.with(|shown| {
            let mut shown = shown.borrow_mut();
            shown.retain_mut(|earlier| matches!(earlier.try_wait(), Ok(None)));
            shown.push(child);
        }),
        Err(e) => {
            notify::show("Couldn't open Settings", &format!("Can't start {}: {e}. If Prism has just been moved or upgraded, quit it and start it again.", program.display()), None, notify::Click::None, true);
        }
    }
}

/// Close the windows, as Prism quits.
pub fn close() {
    for mut child in SHOWN.with(|shown| std::mem::take(&mut *shown.borrow_mut())) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

// --- In the process that shows the windows ------------------------------------------------------

/// How long the resident gets to answer. It answers from its main loop, in a millisecond or two.
const WAIT: Duration = Duration::from_secs(3);

/// Show a window and stay until it's closed. Started a second time, this hands the page to
/// the process that's already showing one, which is what an application id is for.
pub fn run(page: Page) -> i32 {
    // Before GTK sets up its fonts, so that they include it.
    text::ui_face();
    let app = adw::Application::builder().application_id(util::APP_ID).flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE).build();
    app.connect_command_line(|app, line| {
        let asked = [Page::Welcome, Page::Allow].into_iter().find(|page| line.arguments().iter().any(|arg| arg == page.flag()));
        show(app, asked.unwrap_or(Page::General));
        glib::ExitCode::SUCCESS
    });
    app.run_with_args(&["prism", page.flag()]).into()
}

fn show(app: &adw::Application, page: Page) {
    let name = match page {
        Page::General => "settings",
        Page::Welcome => "welcome",
        Page::Allow => "allow",
    };
    if let Some(open) = app.windows().into_iter().find(|window| window.widget_name() == name) {
        return open.present();
    }
    gtk::Window::set_default_icon_name(util::APP_ID);
    let window = match page {
        Page::General => settings_window(app),
        Page::Welcome => welcome_window(app),
        Page::Allow => allow_window(app),
    };
    window.set_widget_name(name);
    window.present();
}

/// What the windows show: the settings, and what the resident says about the shortcuts.
struct State {
    settings: Settings,
    status: hotkey::Status,
    /// Whether a running Prism answered. Without one, as when this is started by hand, the
    /// settings file is read and written here.
    resident: bool,
    /// False if the settings file couldn't be read or made sense of, so these may not be what it
    /// says.
    from_file: bool,
    /// The shortcuts that couldn't be taken, by their place in `hotkey::IDS`, with why.
    problems: Vec<(usize, String)>,
}

fn status_from(v: &serde_json::Value) -> hotkey::Status {
    hotkey::Status {
        how: v["how"].as_str().unwrap_or("none").to_string(),
        bound: v["bound"].as_array().map(|list| list.iter().map(|keys| keys.as_str().unwrap_or_default().to_string()).collect()).unwrap_or_default(),
        note: v["note"].as_str().unwrap_or_default().to_string(),
    }
}

impl State {
    fn read() -> State {
        if let Some(v) = ipc::ask("get", WAIT).and_then(|answer| serde_json::from_str::<serde_json::Value>(&answer).ok())
            && let Loaded::Ok(settings) = Settings::load(Some(&v["settings"].to_string()))
        {
            return State { settings, status: status_from(&v["status"]), resident: true, from_file: v["from_file"].as_bool().unwrap_or(true), problems: Vec::new() };
        }
        let (settings, from_file) = match Settings::read(&util::settings_path(), 4, Settings::load) {
            Loaded::Ok(settings) => (settings, true),
            Loaded::Missing(_) => (app::first_settings(), true),
            Loaded::Invalid(..) | Loaded::Unreadable(..) => (app::first_settings(), false),
        };
        let status = hotkey::Status { how: "none".to_string(), note: "Prism isn't running, so its shortcuts are off.".to_string(), ..Default::default() };
        State { settings, status, resident: false, from_file, problems: Vec::new() }
    }
}

/// Write the settings file from here, when there's no resident to do it. The answer is in the
/// resident's words.
fn save_alone(settings: &Settings, from_file: bool) -> &'static str {
    let path = util::settings_path();
    // A file with an error in it is left as its owner wrote it, and so is one that can't be read.
    match Settings::read(&path, 4, Settings::load) {
        Loaded::Invalid(..) => return "file_has_error",
        Loaded::Unreadable(..) => return "could_not_read",
        // These are defaults, and what the file says can be read now.
        Loaded::Ok(_) if !from_file => return "read_since",
        Loaded::Ok(_) | Loaded::Missing(_) => {}
    }
    let Ok(text) = serde_json::to_string_pretty(settings) else { return "could_not_write" };
    if let Some(folder) = path.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    if util::write_atomic(&path, text.as_bytes()).is_ok() { "yes" } else { "could_not_write" }
}

/// What a key press is being listened for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Listening {
    /// A capture shortcut, by its place in `hotkey::IDS`.
    Shortcut(usize),
    /// A tool's letter.
    Tool(Tool),
}

/// The parts of the Shortcuts page that change as keys are recorded.
#[derive(Default)]
struct Keys {
    /// Where Prism decides the keys: each shortcut's row and its button.
    shortcuts: Vec<(adw::ActionRow, gtk::Button)>,
    /// Where the desktop decides them: the keys it has for each shortcut.
    bound: Vec<gtk::Label>,
    /// The group whose description carries what the resident says about the shortcuts.
    group: Option<(adw::PreferencesGroup, String)>,
    tools: Vec<(Tool, adw::ActionRow, gtk::Button)>,
    reset_tools: Option<gtk::Button>,
    listening: Option<Listening>,
    /// Why the last keys pressed while listening couldn't be used.
    said: Option<String>,
}

struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    state: RefCell<State>,
    keys: RefCell<Keys>,
    /// Carries Prism's violet when that's the accent chosen; empty otherwise.
    accent: gtk::CssProvider,
}

impl Ui {
    fn new(app: &adw::Application, title: &str, (width, height): (i32, i32)) -> Rc<Ui> {
        let window = adw::ApplicationWindow::builder().application(app).title(title).default_width(width).default_height(height).build();
        let ui = Rc::new(Ui { window, toasts: adw::ToastOverlay::new(), state: RefCell::new(State::read()), keys: RefCell::default(), accent: gtk::CssProvider::new() });
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &ui.accent, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        // Prism's own typeface, as everywhere else in it, and the desktop's if it couldn't be loaded.
        let font = gtk::CssProvider::new();
        font.load_from_string(&format!("window, popover, tooltip {{ font-family: {}; }}", text::ui_face()));
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &font, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        ui.show_accent();
        ui
    }

    fn settings(&self) -> Settings {
        self.state.borrow().settings.clone()
    }

    /// Change the settings and have them saved, saying so here if that fails.
    fn change(&self, edit: impl FnOnce(&mut Settings)) {
        let (json, resident) = {
            let mut state = self.state.borrow_mut();
            // All the settings are sent, not just this one, so they're read again first. The file
            // may have been edited since the window opened, or the welcome closed, and sending
            // what this window remembers would undo that.
            let now = State::read();
            if now.from_file || now.resident {
                *state = now;
            }
            edit(&mut state.settings);
            let mut json = serde_json::to_value(&state.settings).unwrap_or_default();
            json["from_file"] = state.from_file.into();
            (json.to_string(), state.resident)
        };
        let answer = if resident { ipc::ask(&format!("apply {json}"), WAIT).and_then(|answer| serde_json::from_str::<serde_json::Value>(&answer).ok()) } else { None };
        let saved = match &answer {
            Some(v) => {
                let mut state = self.state.borrow_mut();
                state.status = status_from(&v["status"]);
                state.problems = v["hotkey_problems"].as_array().map(|list| list.iter().filter_map(|p| Some((p[0].as_u64()? as usize, p[1].as_str()?.to_string()))).collect()).unwrap_or_default();
                v["saved"].as_str().unwrap_or("yes").to_string()
            }
            None => {
                let state = self.state.borrow();
                save_alone(&state.settings, state.from_file).to_string()
            }
        };
        match saved.as_str() {
            "file_has_error" => self.say("Not saved: the settings file has an error"),
            "read_since" => {
                *self.state.borrow_mut() = State::read();
                self.say("Not saved: your settings file could be read again just then. Try once more.");
            }
            "could_not_read" => self.say("Not saved: couldn't read the settings file"),
            "could_not_write" => self.say("Not saved: couldn't write the settings file"),
            _ => {}
        }
        self.show_accent();
    }

    fn say(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(text));
    }

    /// Colour the window's own buttons and switches as the overlay's will be. The desktop's
    /// accent needs nothing: libadwaita follows it already.
    fn show_accent(&self) {
        let css = match self.state.borrow().settings.accent {
            Accent::Violet => {
                let text = look::accent(Accent::Violet, adw::StyleManager::default().is_dark());
                format!(":root {{ --accent-bg-color: #7c3aed; --accent-color: {}; }}", text.to_hex())
            }
            Accent::Windows => String::new(),
        };
        self.accent.load_from_string(&css);
    }
}

// --- Rows ---------------------------------------------------------------------------------------

fn group(title: &str, description: Option<&str>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_title(title);
    group.set_description(description);
    group
}

/// A row of plain text. Rows read their text as markup unless told not to, and a folder or a
/// command can have an ampersand in it.
fn row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row
}

fn switch(ui: &Rc<Ui>, title: &str, subtitle: &str, on: bool, set: impl Fn(&mut Settings, bool) + 'static) -> adw::SwitchRow {
    let row = adw::SwitchRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_active(on);
    let ui = ui.clone();
    row.connect_active_notify(move |row| ui.change(|s| set(s, row.is_active())));
    row
}

/// A row that chooses one of a few things, with a line under it that says what the chosen
/// one does.
fn choice<T: Copy + PartialEq + 'static>(ui: &Rc<Ui>, title: &str, choices: Vec<(String, T)>, now: T, describe: impl Fn(T) -> String + 'static, set: impl Fn(&mut Settings, T) + 'static) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    let names: Vec<&str> = choices.iter().map(|(name, _)| name.as_str()).collect();
    row.set_model(Some(&gtk::StringList::new(&names)));
    let chosen = choices.iter().position(|(_, value)| *value == now).unwrap_or(0);
    row.set_selected(chosen as u32);
    row.set_subtitle(&describe(choices[chosen].1));
    let ui = ui.clone();
    row.connect_selected_notify(move |row| {
        let Some((_, value)) = choices.get(row.selected() as usize) else { return };
        row.set_subtitle(&describe(*value));
        ui.change(|s| set(s, *value));
    });
    row
}

fn named<T: Copy>(choices: &[(&str, T)]) -> Vec<(String, T)> {
    choices.iter().map(|(name, value)| (name.to_string(), *value)).collect()
}

/// A small button at the end of a row.
fn side_button(label: &str) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.set_valign(gtk::Align::Center);
    button
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

/// "Start Prism when I sign in". It isn't in the settings file: the autostart entry is the
/// setting, so switching it off by hand in the desktop's own list shows here too.
fn autostart_row(ui: &Rc<Ui>) -> adw::SwitchRow {
    let row = adw::SwitchRow::new();
    row.set_title("Start Prism when I sign in");
    row.set_subtitle(if tray::shown() { "It waits quietly in the tray." } else { "It waits quietly for its shortcuts." });
    row.set_active(autostart::enabled());
    let ui = ui.clone();
    row.connect_active_notify(move |row| {
        if let Err(why) = autostart::set(row.is_active()) {
            ui.say(&why);
        }
    });
    row
}

const ENTER: [(&str, EnterAction); 3] = [("Copy", EnterAction::Copy), ("Save", EnterAction::Save), ("Both", EnterAction::CopyAndSave)];

fn enter_row(ui: &Rc<Ui>) -> adw::ComboRow {
    let describe = |action| {
        match action {
            EnterAction::Copy => "Copy to the clipboard. Ctrl+C always copies, and Ctrl+S always saves.",
            EnterAction::Save => "Save to your folder. Ctrl+C always copies, and Ctrl+S always saves.",
            EnterAction::CopyAndSave => "Copy and save. Ctrl+C always copies, and Ctrl+S always saves.",
        }
        .to_string()
    };
    choice(ui, "Finishing does", named(&ENTER), ui.settings().enter_action, describe, |s, action| s.enter_action = action)
}

// --- Settings -----------------------------------------------------------------------------------

fn settings_window(app: &adw::Application) -> adw::ApplicationWindow {
    let ui = Ui::new(app, "Prism Settings", (720, 780));
    let stack = adw::ViewStack::new();
    stack.add_titled_with_icon(&general_page(&ui), Some("general"), "General", "preferences-system-symbolic");
    stack.add_titled_with_icon(&shortcuts_page(&ui), Some("shortcuts"), "Shortcuts", "input-keyboard-symbolic");
    stack.add_titled_with_icon(&capturing_page(&ui), Some("capturing"), "Capturing", "camera-photo-symbolic");
    stack.add_titled_with_icon(&saving_page(&ui), Some("saving"), "Saving", "folder-symbolic");
    refresh_keys(&ui);
    // For looking at a page without clicking through to it.
    if let Ok(page) = std::env::var("PRISM_SETTINGS_PAGE") {
        stack.set_visible_child_name(&page);
    }

    let switcher = adw::ViewSwitcher::new();
    switcher.set_stack(Some(&stack));
    switcher.set_policy(adw::ViewSwitcherPolicy::Wide);
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&switcher));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    ui.toasts.set_child(Some(&stack));
    view.set_content(Some(&ui.toasts));
    ui.window.set_content(Some(&view));

    // Too narrow for the tabs beside the window's buttons, or text too big for them: they go to a
    // bar along the bottom instead of being cut short. "sp" is a width that grows with the text.
    let bar = adw::ViewSwitcherBar::new();
    bar.set_stack(Some(&stack));
    view.add_bottom_bar(&bar);
    ui.window.set_size_request(360, 300);
    let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, 640.0, adw::LengthUnit::Sp));
    narrow.add_setter(&bar, "reveal", Some(&true.to_value()));
    narrow.add_setter(&header, "title-widget", Some(&None::<gtk::Widget>.to_value()));
    ui.window.add_breakpoint(narrow);

    // Keys go to whatever is listening before any button or row sees them.
    let heard = gtk::EventControllerKey::new();
    heard.set_propagation_phase(gtk::PropagationPhase::Capture);
    heard.connect_key_pressed({
        let ui = ui.clone();
        move |_, key, code, held| key_pressed(&ui, key, code, held)
    });
    ui.window.add_controller(heard);
    // Listening ends when the window is left, so the shortcuts don't stay off behind it.
    ui.window.connect_is_active_notify({
        let ui = ui.clone();
        move |window| {
            if !window.is_active() && ui.keys.borrow().listening.is_some() {
                listen(&ui, None);
            }
        }
    });
    if ui.state.borrow().status.how == "portal" {
        follow_the_desktop(&ui);
    }
    ui.window.clone()
}

/// Where the desktop keeps the shortcuts, they change without Prism being told by whom: ask
/// the resident now and then while the window is open.
fn follow_the_desktop(ui: &Rc<Ui>) {
    let ui = ui.clone();
    glib::timeout_add_seconds_local(2, move || {
        if !ui.window.is_visible() {
            return glib::ControlFlow::Break;
        }
        if let Some(v) = ipc::ask("status", WAIT).and_then(|answer| serde_json::from_str::<serde_json::Value>(&answer).ok()) {
            ui.state.borrow_mut().status = status_from(&v);
            refresh_keys(&ui);
        }
        glib::ControlFlow::Continue
    });
}

fn general_page(ui: &Rc<Ui>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    let s = ui.settings();

    let startup = group("Startup", None);
    startup.add(&autostart_row(ui));
    if !tray::shown() {
        let hint = if session::is_desktop("GNOME") { " On GNOME, the AppIndicator extension adds one." } else { "" };
        startup.add(&row("No tray icon here", &format!("{} shows no tray icons, so Prism works from its shortcuts and your app launcher.{hint}", session::desktop_name())));
    }
    page.add(&startup);

    let appearance = group("Appearance", None);
    let describe = |accent| {
        match accent {
            Accent::Windows => "The accent colour of your desktop.",
            Accent::Violet => "Prism's own violet, from its icon.",
        }
        .to_string()
    };
    appearance.add(&choice(ui, "Accent colour", named(&[("System", Accent::Windows), ("Violet", Accent::Violet)]), s.accent, describe, |s, accent| s.accent = accent));
    page.add(&appearance);

    let about = group("About", None);
    about.add(&row("Prism", &format!("Version {}", env!("CARGO_PKG_VERSION"))));
    let path = util::settings_path();
    let file = row("Settings file", &path.display().to_string());
    let show = side_button("Show");
    show.add_css_class("flat");
    show.connect_clicked(move |_| util::reveal(&path));
    file.add_suffix(&show);
    about.add(&file);
    page.add(&about);
    page
}

/// What each capture shortcut is called and does, in the order of `hotkey::IDS`.
const SHORTCUT_ROWS: [(&str, &str); hotkey::SLOTS] = [
    ("Capture a region", "Drag to select, or click a window."),
    ("Capture the screen", "The whole screen under the pointer, straight away."),
    ("Copy text from the screen", "Select a region and the text in it is copied."),
    ("Capture the last region again", "The same part of the screen as last time, copied or saved straight away."),
    ("Mark up the last region again", "The same part of the screen as last time, chosen and ready to draw on."),
];

/// What a capture shortcut does, on the session this is.
fn about_shortcut(slot: usize) -> &'static str {
    if slot == 0 && !capture::knows_windows() {
        return "Drag to select.";
    }
    // See `app::has_to_ask_which_screen`.
    if slot == 1 && !capture::knows_pointer() { "The whole screen, straight away. With several monitors, click the one you want." } else { SHORTCUT_ROWS[slot].1 }
}

/// The switches that do the same from a command line, for binding in the desktop's settings.
const SWITCHES: [&str; hotkey::SLOTS] = ["--region", "--screen", "--text", "--last", "--last-markup"];

fn slot_text(s: &Settings, slot: usize) -> &str {
    let h = &s.hotkeys;
    [&h.region, &h.screen, &h.text, &h.last, &h.last_markup][slot.min(hotkey::SLOTS - 1)]
}

fn slot_mut(s: &mut Settings, slot: usize) -> &mut String {
    let h = &mut s.hotkeys;
    match slot {
        0 => &mut h.region,
        1 => &mut h.screen,
        2 => &mut h.text,
        3 => &mut h.last,
        _ => &mut h.last_markup,
    }
}

/// Shortcut text as the key caps say it: "Ctrl+Alt+PrtSc".
fn caps(keys: &str) -> String {
    keys.split('+').map(|part| hotkey::cap_label(part.trim())).collect::<Vec<_>>().join("+")
}

fn shortcuts_page(ui: &Rc<Ui>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    let (how, note) = {
        let state = ui.state.borrow();
        (state.status.how.clone(), state.status.note.clone())
    };
    let desktop = session::desktop_name();

    let keys = group("Capture keys", None);
    match how.as_str() {
        // Prism has the keys itself, so they're recorded here.
        "x11" => {
            keys.set_description(Some("Click a shortcut and press new keys. While it listens, Backspace puts back the default and Delete turns it off."));
            for (slot, (title, _)) in SHORTCUT_ROWS.iter().enumerate() {
                let line = row(title, "");
                let button = side_button("");
                button.connect_clicked({
                    let ui = ui.clone();
                    move |_| toggle_listening(&ui, Listening::Shortcut(slot))
                });
                line.add_suffix(&button);
                line.set_activatable_widget(Some(&button));
                keys.add(&line);
                ui.keys.borrow_mut().shortcuts.push((line, button));
            }
        }
        // The desktop has them: it asked once, and shows and changes them in its own settings.
        "portal" => {
            let says = format!("{desktop} keeps Prism's shortcuts. It asks you to confirm them once, and they're changed in its own settings.");
            let change = side_button("Change\u{2026}");
            change.add_css_class("flat");
            change.connect_clicked({
                let ui = ui.clone();
                let desktop = desktop.clone();
                move |_| {
                    if ipc::ask("configure-shortcuts", WAIT).as_deref() != Some("ok") {
                        ui.say(&format!("Open {desktop}'s settings to change them."));
                    }
                }
            });
            keys.set_header_suffix(Some(&change));
            for (slot, (title, _)) in SHORTCUT_ROWS.iter().enumerate() {
                let line = row(title, about_shortcut(slot));
                let bound = gtk::Label::new(None);
                bound.add_css_class("dim-label");
                line.add_suffix(&bound);
                keys.add(&line);
                ui.keys.borrow_mut().bound.push(bound);
            }
            ui.keys.borrow_mut().group = Some((keys.clone(), says));
        }
        // Nobody will hand Prism a key press, so say what to bind instead.
        _ => {
            let why = if note.is_empty() { "Prism can't set shortcuts here.".to_string() } else { note };
            keys.set_description(Some(&format!("{why} Add your own in the desktop's keyboard settings, with these commands.")));
            for (slot, (title, _)) in SHORTCUT_ROWS.iter().enumerate() {
                let command = util::command_line(SWITCHES[slot]);
                let line = row(title, &command);
                line.set_subtitle_selectable(true);
                line.add_css_class("property");
                let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
                copy.set_valign(gtk::Align::Center);
                copy.set_tooltip_text(Some("Copy the command"));
                copy.add_css_class("flat");
                copy.connect_clicked({
                    let ui = ui.clone();
                    move |button| {
                        button.clipboard().set_text(&command);
                        ui.say("Copied");
                    }
                });
                line.add_suffix(&copy);
                keys.add(&line);
            }
        }
    }
    page.add(&keys);

    let letters = group("Tool letters", Some("Click a letter, then press another. Giving a tool a letter another tool has swaps them. C, F and O are kept for the colour picker, the whole screen and copying text."));
    let reset = side_button("Reset to defaults");
    reset.connect_clicked({
        let ui = ui.clone();
        move |_| {
            listen(&ui, None);
            ui.change(|s| s.tool_keys = ToolKeys::default());
            refresh_keys(&ui);
        }
    });
    for tool in Tool::ALL {
        let line = row(tool.label(), "");
        let button = side_button("");
        button.connect_clicked({
            let ui = ui.clone();
            move |_| toggle_listening(&ui, Listening::Tool(tool))
        });
        line.add_suffix(&button);
        line.set_activatable_widget(Some(&button));
        letters.add(&line);
        ui.keys.borrow_mut().tools.push((tool, line, button));
    }
    page.add(&letters);
    // Under the list, at its end: beside the heading it would squeeze the note there.
    let foot = adw::PreferencesGroup::new();
    reset.set_halign(gtk::Align::End);
    foot.add(&reset);
    page.add(&foot);
    ui.keys.borrow_mut().reset_tools = Some(reset);
    page
}

fn toggle_listening(ui: &Rc<Ui>, what: Listening) {
    let now = ui.keys.borrow().listening;
    listen(ui, if now == Some(what) { None } else { Some(what) });
}

/// Start listening for a key, or stop.
fn listen(ui: &Rc<Ui>, what: Option<Listening>) {
    let was = {
        let mut keys = ui.keys.borrow_mut();
        keys.said = None;
        std::mem::replace(&mut keys.listening, what)
    };
    // The resident lets go of the shortcuts meanwhile: pressing one that's taken would start
    // a capture instead of being heard here.
    if ui.state.borrow().resident && was.is_some() != what.is_some() {
        let _ = ipc::ask(if what.is_some() { "pause" } else { "resume" }, WAIT);
    }
    refresh_keys(ui);
}

/// Put what the Shortcuts page shows in step with the settings and with what's listening.
fn refresh_keys(ui: &Rc<Ui>) {
    let state = ui.state.borrow();
    let keys = ui.keys.borrow();
    for (slot, (line, button)) in keys.shortcuts.iter().enumerate() {
        let hearing = keys.listening == Some(Listening::Shortcut(slot));
        let text = slot_text(&state.settings, slot);
        let problem = state.problems.iter().find(|(at, _)| *at == slot).map(|(_, why)| why.as_str());
        button.set_label(&if hearing {
            "Press keys\u{2026}".to_string()
        } else if text.trim().is_empty() {
            "None".to_string()
        } else {
            caps(text)
        });
        set_class(button, "suggested-action", hearing);
        line.set_subtitle(match (hearing, &keys.said, problem) {
            (true, Some(said), _) => said,
            (true, None, _) => "Press the keys you want, or Esc to leave it as it was.",
            (false, _, Some(why)) => why,
            (false, _, None) => about_shortcut(slot),
        });
        set_class(line, "error", !hearing && problem.is_some());
    }
    for (slot, label) in keys.bound.iter().enumerate() {
        let bound = state.status.bound.get(slot).map(String::as_str).unwrap_or_default();
        label.set_label(if bound.is_empty() { "Not set" } else { bound });
    }
    if let Some((group, says)) = &keys.group {
        let note = &state.status.note;
        group.set_description(Some(&if note.is_empty() { says.clone() } else { format!("{says}\n{note}") }));
    }
    for (tool, line, button) in &keys.tools {
        let hearing = keys.listening == Some(Listening::Tool(*tool));
        button.set_label(&state.settings.tool_keys.key(*tool).to_string());
        set_class(button, "suggested-action", hearing);
        line.set_subtitle(match (hearing, &keys.said) {
            (true, Some(said)) => said,
            (true, None) => "Press a letter for this tool. Esc cancels and Backspace puts back its default.",
            (false, _) => "",
        });
    }
    if let Some(reset) = &keys.reset_tools {
        reset.set_sensitive(state.settings.tool_keys != ToolKeys::default());
    }
}

/// Shift, Ctrl and the rest on their own: held on the way to a shortcut, not one themselves.
fn is_modifier(keysym: u32) -> bool {
    matches!(keysym, 0xFFE1..=0xFFEE | 0xFE01..=0xFE13 | 0xFF7E | 0xFF7F)
}

/// A change to the settings that a key press asked for.
type Edit = Box<dyn FnOnce(&mut Settings)>;

/// A key pressed in the Settings window. While something is listening the key is its answer,
/// and nothing else in the window gets it.
fn key_pressed(ui: &Rc<Ui>, key: gdk::Key, code: u32, mods: gdk::ModifierType) -> glib::Propagation {
    use glib::translate::IntoGlib;
    let Some(what) = ui.keys.borrow().listening else { return glib::Propagation::Proceed };
    let keysym: u32 = key.into_glib();
    if is_modifier(keysym) {
        return glib::Propagation::Stop;
    }
    let held = hotkey::Held {
        ctrl: mods.contains(gdk::ModifierType::CONTROL_MASK),
        alt: mods.contains(gdk::ModifierType::ALT_MASK),
        shift: mods.contains(gdk::ModifierType::SHIFT_MASK),
        logo: mods.intersects(gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK),
    };
    let bare = !(held.ctrl || held.alt || held.logo);
    if bare && !held.shift && key == gdk::Key::Escape {
        listen(ui, None);
        return glib::Propagation::Stop;
    }
    // What to set, or why not.
    let heard: Result<Edit, String> = match what {
        Listening::Shortcut(slot) => {
            let keys = if bare && key == gdk::Key::BackSpace {
                Ok(slot_text(&app::first_settings(), slot).to_string())
            } else if bare && key == gdk::Key::Delete {
                Ok(String::new())
            } else {
                // With Shift held the key comes as what it would type, "!" for 1. The key's
                // first meaning is the one a shortcut is written with.
                let plain = WidgetExt::display(&ui.window).map_keycode(code).into_iter().flatten().filter(|(at, _)| at.level() == 0).map(|(_, key)| key.into_glib());
                let known = std::iter::once(key.to_lower().into_glib()).chain(plain).find(|sym| hotkey::name_from_keysym(*sym).is_some());
                hotkey::recorded(held, known.unwrap_or(keysym))
            };
            keys.map(|keys| Box::new(move |s: &mut Settings| *slot_mut(s, slot) = keys) as Edit)
        }
        Listening::Tool(tool) => {
            let letter = key.to_unicode().map(|c| c.to_ascii_uppercase());
            if bare && key == gdk::Key::BackSpace {
                Ok(Box::new(move |s: &mut Settings| {
                    s.tool_keys.set(tool, tool.default_key());
                }))
            } else if !bare {
                Err("Just the letter, without Ctrl, Alt or Super.".to_string())
            } else {
                match letter {
                    Some(c) if ToolKeys::usable(c) => Ok(Box::new(move |s: &mut Settings| {
                        s.tool_keys.set(tool, c);
                    })),
                    Some(c) if RESERVED_KEYS.contains(&c) => Err(format!("{c} is kept for something else. Try another.")),
                    _ => Err("Tools take a letter from A to Z. Try another.".to_string()),
                }
            }
        }
    };
    match heard {
        Ok(edit) => {
            // The shortcuts are taken back first, so the answer to the change says whether
            // the new one could be taken.
            listen(ui, None);
            ui.change(edit);
            refresh_keys(ui);
        }
        Err(why) => {
            ui.keys.borrow_mut().said = Some(why);
            refresh_keys(ui);
        }
    }
    glib::Propagation::Stop
}

const QUICK: [(&str, QuickFinish); 5] = [("Off", QuickFinish::Off), ("Shift", QuickFinish::Shift), ("Ctrl", QuickFinish::Ctrl), ("Alt", QuickFinish::Alt), ("Always", QuickFinish::Always)];
const FINISH_KEYS: [(&str, FinishKey); 3] = [("Enter", FinishKey::Enter), ("Esc", FinishKey::Escape), ("Both", FinishKey::Both)];
const SMOOTHING: [(&str, Smoothing); 4] = [("Off", Smoothing::Off), ("Light", Smoothing::Light), ("Medium", Smoothing::Medium), ("Strong", Smoothing::Strong)];
/// The toolbar's places: the name in the list, and what the line under it says.
const TOOLBAR_PLACES: [(&str, &str, ToolbarPlace); 8] = [
    ("Above, left", "Above the region, at its left end.", ToolbarPlace::AboveLeft),
    ("Above, middle", "Above the region, in the middle.", ToolbarPlace::AboveCenter),
    ("Above, right", "Above the region, at its right end.", ToolbarPlace::AboveRight),
    ("Left side", "Standing up along the region's left side.", ToolbarPlace::Left),
    ("Right side", "Standing up along the region's right side.", ToolbarPlace::Right),
    ("Below, left", "Below the region, at its left end.", ToolbarPlace::BelowLeft),
    ("Below, middle", "Below the region, in the middle.", ToolbarPlace::BelowCenter),
    ("Below, right", "Below the region, at its right end.", ToolbarPlace::BelowRight),
];

fn color_name(c: Rgba) -> String {
    const NAMES: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Blue", "Purple", "Black", "White"];
    match Rgba::DEFAULT_PALETTE.iter().position(|known| *known == c) {
        Some(i) => NAMES[i].to_string(),
        None => c.to_hex(),
    }
}

fn capturing_page(ui: &Rc<Ui>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    let s = ui.settings();

    let selecting = group("While you select", None);
    // Where the screen can't be kept live the switch stays, off and greyed, with why: the
    // setting is in the file all the same, and someone coming from Windows will look for it.
    let cannot = app::live_capture_unavailable();
    let live = switch(
        ui,
        "Keep the screen live while you select",
        cannot.unwrap_or("Videos and animations keep playing, and the screen is captured as you let go. Off, it freezes the moment you press the shortcut."),
        s.live_capture && cannot.is_none(),
        |s, on| s.live_capture = on,
    );
    live.set_sensitive(cannot.is_none());
    selecting.add(&live);
    selecting.add(&switch(ui, "Show the magnifier", "A close-up of the pixels under the pointer, with their colour. Press C to copy the colour.", s.magnifier, |s, on| s.magnifier = on));
    let has_pointer = capture::knows_pointer();
    let pointer_says = if has_pointer { "In region and screen captures." } else { "Not on Wayland: the desktop's own screenshots, which Prism uses, leave it out." };
    let pointer = switch(ui, "Include the mouse pointer", pointer_says, s.capture_cursor && has_pointer, |s, on| s.capture_cursor = on);
    pointer.set_sensitive(has_pointer);
    selecting.add(&pointer);
    page.add(&selecting);

    let chosen = group("After you select", Some("If there's no room for the toolbar where you put it, it moves to the other side."));
    let quick_says = |quick| match quick {
        QuickFinish::Off => "The toolbar always opens, ready to mark up.".to_string(),
        QuickFinish::Always => "Every capture finishes the moment it's chosen, with no marking up.".to_string(),
        key => format!("Hold {} as you let go of the mouse to finish at once, without the toolbar.", QUICK.iter().find(|(_, q)| *q == key).map_or("it", |(name, _)| name)),
    };
    chosen.add(&choice(ui, "Finish straight away", named(&QUICK), s.quick_finish, quick_says, |s, quick| s.quick_finish = quick));
    // Select and move is always in hand, so as a tool to pick up it means none.
    let tools: Vec<(String, Option<Tool>)> = Tool::ALL.iter().map(|tool| if *tool == Tool::Select { ("None".to_string(), None) } else { (tool.label().to_string(), Some(*tool)) }).collect();
    let tool_says = |tool: Option<Tool>| match tool {
        None => "None: Select and move is in hand, and drawing tools wait on the toolbar.".to_string(),
        Some(tool) => format!("{}, as soon as a region is chosen. Dragging outside the region chooses a new one.", tool.label()),
    };
    chosen.add(&choice(ui, "Pick up a tool", tools, s.auto_tool.filter(|tool| *tool != Tool::Select), tool_says, |s, tool| s.auto_tool = tool));
    let places: Vec<(String, ToolbarPlace)> = TOOLBAR_PLACES.iter().map(|(name, _, place)| (name.to_string(), *place)).collect();
    // The line is kept short: a long one squeezes the list beside it down to a letter.
    let place_says = |place| TOOLBAR_PLACES.iter().find(|(_, _, p)| *p == place).map_or("", |(_, says, _)| says).to_string();
    chosen.add(&choice(ui, "Where the toolbar goes", places, s.toolbar_place, place_says, |s, place| s.toolbar_place = place));
    page.add(&chosen);

    let done = group("When you're done", None);
    let finish_says = |key| {
        match key {
            FinishKey::Enter => "Esc cancels. Double-clicking the region finishes too.",
            FinishKey::Escape => "Enter does nothing, and the toolbar's close button cancels.",
            FinishKey::Both => "Either key finishes, and the toolbar's close button cancels.",
        }
        .to_string()
    };
    done.add(&choice(ui, "Finish with", named(&FINISH_KEYS), s.finish_key, finish_says, |s, key| s.finish_key = key));
    done.add(&enter_row(ui));
    done.add(&switch(ui, "Also save what you copy", "Copied captures go to your folder too, so nothing is lost.", s.save_copies, |s, on| s.save_copies = on));
    page.add(&done);

    let drawing = group("Drawing", None);
    // The eight on the toolbar, and the chosen one if it isn't among them.
    let mut colors: Vec<Rgba> = s.palette.iter().take(8).copied().collect();
    if let Some(c) = s.start_color.filter(|c| !colors.contains(c)) {
        colors.push(c);
    }
    let colors: Vec<(String, Option<Rgba>)> = std::iter::once(("Last used".to_string(), None)).chain(colors.into_iter().map(|c| (color_name(c), Some(c)))).collect();
    let color_says = |color: Option<Rgba>| match color {
        None => "Each capture starts with the colour you drew with last.".to_string(),
        Some(c) => format!("Each capture starts in {}. Keys 1 to 8 still change it as you draw.", color_name(c).to_lowercase()),
    };
    drawing.add(&choice(ui, "Start with this colour", colors, s.start_color, color_says, |s, color| s.start_color = color));
    let mut widths = WIDTHS.to_vec();
    if let Some(w) = s.start_width.filter(|w| !widths.contains(w)) {
        widths.push(w);
        widths.sort_by(f32::total_cmp);
    }
    let widths: Vec<(String, Option<f32>)> = std::iter::once(("Last used".to_string(), None)).chain(widths.into_iter().map(|w| (format!("{w}"), Some(w)))).collect();
    let width_says = |width: Option<f32>| match width {
        None => "Each capture starts with the size you drew with last.".to_string(),
        Some(w) => format!("Each capture starts at size {w}. The scroll wheel still changes it as you draw."),
    };
    drawing.add(&choice(ui, "Start with this size", widths, s.start_width, width_says, |s, width| s.start_width = width));
    let smooth_says = |smoothing| {
        match smoothing {
            Smoothing::Off => "Draw and the highlighter follow the pointer exactly, wobbles and all.",
            Smoothing::Light => "Takes the jitter out of Draw and the highlighter, and leaves the rest as you drew it.",
            Smoothing::Medium => "Irons out the wobble of a light mouse or a trackpad in Draw and the highlighter.",
            Smoothing::Strong => "The smoothest lines. Small loops and sharp corners come out a little rounder.",
        }
        .to_string()
    };
    drawing.add(&choice(ui, "Smooth freehand lines", named(&SMOOTHING), s.smoothing, smooth_says, |s, smoothing| s.smoothing = smoothing));
    page.add(&drawing);

    let reading = group("Copying text", None);
    let tesseract = match ocr::program() {
        Some(program) => row("Text is read by Tesseract", &program.display().to_string()),
        None => row("Tesseract isn't installed", &ocr::how_to_install()),
    };
    tesseract.set_subtitle_selectable(true);
    reading.add(&tesseract);
    page.add(&reading);
    page
}

/// What the next file will be called.
fn example_name(pattern: &str) -> String {
    let pattern = if pattern.trim().is_empty() { Settings::default().file_name } else { pattern.to_string() };
    format!("{}.png", naming::format_name(&pattern, util::now_stamp(), 1920, 1080))
}

fn saving_page(ui: &Rc<Ui>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    let s = ui.settings();

    let place = group("Where captures go", Some("Left empty, captures go to your Screenshots folder."));
    let folder = adw::EntryRow::new();
    folder.set_use_markup(false);
    folder.set_title("Folder");
    folder.set_text(&s.save_dir);
    folder.connect_changed({
        let ui = ui.clone();
        move |folder| ui.change(|s| s.save_dir = folder.text().to_string())
    });
    let browse = side_button("Browse\u{2026}");
    browse.add_css_class("flat");
    browse.connect_clicked({
        let (ui, folder) = (ui.clone(), folder.clone());
        move |_| {
            let typed = folder.text();
            let from = if typed.trim().is_empty() { util::default_save_dir() } else { util::typed_folder(&typed) };
            let dialog = gtk::FileDialog::builder().title("Where captures go").modal(true).initial_folder(&gio::File::for_path(from)).build();
            let folder = folder.clone();
            dialog.select_folder(Some(&ui.window), gio::Cancellable::NONE, move |picked| {
                if let Some(path) = picked.ok().and_then(|file| file.path()) {
                    folder.set_text(&path.to_string_lossy());
                }
            });
        }
    });
    folder.add_suffix(&browse);
    place.add(&folder);
    page.add(&place);

    let naming = group("File name", Some("The date, time and size fill in when you save."));
    let name = adw::EntryRow::new();
    name.set_use_markup(false);
    name.set_title("Name");
    name.set_text(&s.file_name);
    let next = row("The next file", &example_name(&s.file_name));
    name.connect_changed({
        let (ui, next) = (ui.clone(), next.clone());
        move |name| {
            let pattern = name.text().to_string();
            next.set_subtitle(&example_name(&pattern));
            ui.change(|s| s.file_name = pattern);
        }
    });
    naming.add(&name);
    let parts = row("Add to the name", "");
    for (label, piece) in [("Date", "{date}"), ("Time", "{time}"), ("Size", "{w}x{h}")] {
        let chip = side_button(label);
        chip.connect_clicked({
            let name = name.clone();
            move |_| {
                // Where the cursor was left, or at the end if it never went in.
                let mut at = if name.position() > 0 { name.position() } else { name.text().chars().count() as i32 };
                name.insert_text(piece, &mut at);
                name.set_position(at);
            }
        });
        parts.add_suffix(&chip);
    }
    naming.add(&parts);
    naming.add(&next);
    page.add(&naming);

    let told = group("Notifications", None);
    told.add(&switch(ui, "Show a notification after copying or saving", "With a thumbnail of the capture, and a button that shows the file.", s.notify, |s, on| s.notify = on));
    page.add(&told);
    page
}

// --- The welcome --------------------------------------------------------------------------------

/// Prism's icon, drawn here so it shows whether or not Prism is installed.
fn icon(size: i32) -> gtk::Image {
    // Twice the size, so it stays sharp on a dense screen.
    let pixmap = prism_core::icon::render_rgba(size as u32 * 2);
    let texture = gdk::MemoryTexture::new(pixmap.width() as i32, pixmap.height() as i32, gdk::MemoryFormat::R8g8b8a8Premultiplied, &glib::Bytes::from(pixmap.data()), pixmap.width() as usize * 4);
    let image = gtk::Image::from_paintable(Some(&texture));
    image.set_pixel_size(size);
    image
}

fn words(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_justify(gtk::Justification::Center);
    label.add_css_class(class);
    label
}

/// One page of the welcome: a heading, a line under it, and whatever comes below.
fn welcome_page(top: Option<&gtk::Widget>, title: &str, text: &str, below: &[gtk::Widget]) -> gtk::Widget {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 14);
    column.set_valign(gtk::Align::Center);
    for margin in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom, gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
        margin(column.upcast_ref(), 24);
    }
    if let Some(top) = top {
        column.append(top);
    }
    column.append(&words(title, "title-1"));
    column.append(&words(text, "body"));
    for widget in below {
        column.append(widget);
    }
    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(500);
    clamp.set_hexpand(true);
    clamp.set_child(Some(&column));
    // A page taller than its window scrolls. Without this it pushes the buttons under it out of
    // the window, as the longer text did where the desktop has no shortcuts to give.
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    // A scrolling area doesn't pass its child's wish for width on, and the pages would sit side by side.
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.set_child(Some(&clamp));
    scroll.upcast()
}

/// The keys that capture a region now, if any do.
fn region_keys(state: &State) -> Option<String> {
    match state.status.how.as_str() {
        "x11" => Some(caps(&state.settings.hotkeys.region)).filter(|keys| !keys.trim().is_empty() && !state.problems.iter().any(|(slot, _)| *slot == 0)),
        "portal" => state.status.bound.first().filter(|keys| !keys.is_empty()).cloned(),
        _ => None,
    }
}

/// How to start a capture, for the welcome's last page.
fn how_to_capture(state: &State) -> String {
    match region_keys(state) {
        Some(keys) => format!("Press {keys} to capture."),
        None if tray::shown() => "Click Prism's icon in the tray to capture.".to_string(),
        None => "Start Prism from your app launcher to capture.".to_string(),
    }
}

/// Have the desktop ask whether Prism may take screenshots, and call `answered` with nothing, or
/// with what to say about it. `then` is "capture" to go on with a capture that was refused.
fn ask_to_be_allowed(then: &'static str, answered: impl FnOnce(Result<(), String>) + 'static) {
    glib::spawn_future_local(async move {
        // A little longer than the resident waits for the desktop.
        let answer = gio::spawn_blocking(move || ipc::ask(format!("allow-screenshots {then}").trim_end(), Duration::from_secs(100))).await.ok().flatten();
        answered(match answer.as_deref() {
            Some("ok") => Ok(()),
            Some(why) if !why.is_empty() => Err(why.trim_start_matches("no ").to_string()),
            _ => Err("Prism isn't answering. Start it again, then try once more.".to_string()),
        });
    });
}

/// The welcome's row about screenshots, with a button that has the desktop ask now, while there's
/// a window of Prism's for it to ask in.
fn allow_row(says: &str, action: &str) -> adw::ActionRow {
    let line = row("Screenshots", says);
    let button = gtk::Button::with_label(action);
    button.set_valign(gtk::Align::Center);
    line.add_suffix(&button);
    button.connect_clicked({
        let line = line.clone();
        move |button| {
            button.set_sensitive(false);
            let (line, button) = (line.clone(), button.clone());
            ask_to_be_allowed("", move |answer| match answer {
                Ok(()) => {
                    button.set_visible(false);
                    line.set_subtitle("Prism is allowed to take screenshots.");
                }
                Err(why) => {
                    button.set_label("Ask again");
                    button.set_sensitive(true);
                    line.set_subtitle(&why);
                }
            });
        }
    });
    line
}

/// Shown when a capture was refused because the desktop hasn't asked about screenshots yet.
fn allow_window(app: &adw::Application) -> adw::ApplicationWindow {
    let ui = Ui::new(app, "Prism", (460, 480));
    let desktop = session::desktop_name();
    let button = gtk::Button::with_label("Continue");
    button.add_css_class("suggested-action");
    button.add_css_class("pill");
    button.set_halign(gtk::Align::Center);
    button.set_margin_top(10);
    let why = words("Choose Allow in the next question. Your capture then goes ahead, and you won't be asked again.", "dim-label");
    let page = welcome_page(
        Some(icon(72).upcast_ref()),
        "Allow screenshots",
        &format!("{desktop} needs your permission before Prism can capture the screen."),
        &[why.clone().upcast(), button.clone().upcast()],
    );
    button.connect_clicked({
        let window = ui.window.clone();
        move |button| {
            button.set_sensitive(false);
            let (window, why, button) = (window.clone(), why.clone(), button.clone());
            ask_to_be_allowed("capture", move |answer| match answer {
                Ok(()) => window.close(),
                Err(says) => {
                    why.set_label(&says);
                    button.set_label("Ask again");
                    button.set_sensitive(true);
                }
            });
        }
    });
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    ui.window.set_content(Some(&view));
    ui.window.set_default_widget(Some(&button));
    ui.window.clone()
}

fn welcome_window(app: &adw::Application) -> adw::ApplicationWindow {
    let ui = Ui::new(app, "Welcome to Prism", (600, 680));
    let desktop = session::desktop_name();
    let wayland = session::display() == session::Display::Wayland;
    let pages = adw::Carousel::new();
    pages.set_vexpand(true);

    let about = group("", None);
    let windows = capture::knows_windows();
    about.add(&row("Choose what to capture", if windows { "Drag over a region, or click a window. F takes the whole screen." } else { "Drag over a region. F takes the whole screen." }));
    about.add(&row("Mark it up in place", "Arrows, boxes, text, numbered steps and blur, from the toolbar beside it."));
    about.add(&row("Kept on this computer", "No account and nothing sent anywhere. Captures go only where you copy or save them."));
    pages.append(&welcome_page(Some(icon(96).upcast_ref()), "Welcome to Prism", "Capture the screen, mark it up right where you took it, and copy or save it with one key.", &[about.upcast()]));

    // The shortcut, and what the desktop will ask before it and the first capture work.
    let (how, note, keys, suggested) = {
        let state = ui.state.borrow();
        (state.status.how.clone(), state.status.note.clone(), region_keys(&state), caps(&state.settings.hotkeys.region))
    };
    let mut below: Vec<gtk::Widget> = Vec::new();
    let says = match (how.as_str(), &keys) {
        (_, Some(keys)) => {
            below.push(words(keys, "title-2").upcast());
            below.push(words("The other shortcuts, for the whole screen, copying text and the last region, are in Settings, under Shortcuts.", "dim-label").upcast());
            format!("Press it anywhere, in any app, to capture a region{}.", if windows { " or a window" } else { "" })
        }
        ("portal", None) => format!("{desktop} keeps the shortcuts of every app, and asks you to confirm Prism's once. Prism suggests {suggested} for capturing a region."),
        ("x11", None) => "No shortcut is set for capturing a region. Choose one in Settings, under Shortcuts.".to_string(),
        _ => {
            let command = words(&util::command_line("--region"), "monospace");
            command.set_selectable(true);
            below.push(command.upcast());
            let why = if note.is_empty() { "Prism can't set shortcuts here.".to_string() } else { note.clone() };
            format!("{why} Add one in the desktop's keyboard settings, with this command.")
        }
    };
    if wayland {
        let asks = group(&format!("What {desktop} asks you to allow"), None);
        if how == "portal" {
            asks.add(&row("Shortcuts", "A dialog lists Prism's shortcuts when it first starts. Add them there to turn them on."));
        }
        asks.add(&match Allowed::parse(&ipc::ask("allowed", WAIT).unwrap_or_default()) {
            Allowed::NotAsked => allow_row(&format!("{desktop} has to ask before Prism's first capture. Choose Allow in its question, and it isn't asked again."), "Ask now"),
            Allowed::No => allow_row(capture::TURNED_DOWN, "Ask again"),
            Allowed::Yes => row("Screenshots", "Prism is allowed to take screenshots."),
            Allowed::Unknown => row("Screenshots", "The first capture may ask whether Prism can take screenshots. Allow it, and it isn't asked again."),
        });
        below.push(asks.upcast());
    }
    pages.append(&welcome_page(None, "Your shortcut", &says, &below));

    let likes = group("", None);
    likes.add(&enter_row(&ui));
    likes.add(&autostart_row(&ui));
    pages.append(&welcome_page(None, "How you like to capture", "Change any of these later in Settings.", &[likes.upcast()]));

    let after = group("", None);
    after.add(&row("Once you've chosen a region", "Draw on it if you like, then press Enter to copy or save it, as you chose. Esc closes without capturing."));
    let ready = words(&how_to_capture(&ui.state.borrow()), "body");
    let last = gtk::Box::new(gtk::Orientation::Vertical, 14);
    last.append(&ready);
    last.append(&after);
    pages.append(&welcome_page(None, "You're all set", "", &[last.upcast()]));

    let back = gtk::Button::with_label("Back");
    back.set_sensitive(false);
    let next = gtk::Button::with_label("Next");
    next.add_css_class("suggested-action");
    let dots = adw::CarouselIndicatorDots::new();
    dots.set_carousel(Some(&pages));
    dots.set_hexpand(true);
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    for margin in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom, gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
        margin(bar.upcast_ref(), 12);
    }
    bar.append(&back);
    bar.append(&dots);
    bar.append(&next);

    let at = |pages: &adw::Carousel| pages.position().round() as u32;
    back.connect_clicked({
        let pages = pages.clone();
        move |_| pages.scroll_to(&pages.nth_page(at(&pages).saturating_sub(1)), true)
    });
    next.connect_clicked({
        let (ui, pages) = (ui.clone(), pages.clone());
        move |_| {
            if at(&pages) + 1 >= pages.n_pages() {
                ui.window.close();
            } else {
                pages.scroll_to(&pages.nth_page(at(&pages) + 1), true);
            }
        }
    });
    pages.connect_page_changed({
        let (ui, back, next) = (ui.clone(), back.clone(), next.clone());
        move |pages, page| {
            let last = page + 1 >= pages.n_pages();
            back.set_sensitive(page > 0);
            next.set_label(if last { "Done" } else { "Next" });
            // The desktop's dialog about the shortcuts may have been answered since the
            // window opened, so the last page asks again which keys there are.
            if last && let Some(v) = ipc::ask("status", WAIT).and_then(|answer| serde_json::from_str::<serde_json::Value>(&answer).ok()) {
                ui.state.borrow_mut().status = status_from(&v);
                ready.set_label(&how_to_capture(&ui.state.borrow()));
            }
        }
    });

    // For looking at a page without clicking through to it.
    if let Some(page) = std::env::var("PRISM_SETTINGS_PAGE").ok().and_then(|page| page.parse::<u32>().ok()).filter(|page| *page < pages.n_pages()) {
        let pages = pages.clone();
        glib::idle_add_local_once(move || pages.scroll_to(&pages.nth_page(page), false));
    }

    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    ui.toasts.set_child(Some(&pages));
    view.set_content(Some(&ui.toasts));
    view.add_bottom_bar(&bar);
    ui.window.set_content(Some(&view));
    // However it's closed, it has been seen: it doesn't come up again by itself.
    ui.window.connect_close_request({
        let ui = ui.clone();
        move |_| {
            if ui.state.borrow().resident {
                let _ = ipc::ask("onboarded", WAIT);
            } else {
                ui.change(|s| s.onboarded = true);
            }
            glib::Propagation::Proceed
        }
    });
    ui.window.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_caps_read_as_the_keyboard_says_them() {
        assert_eq!(caps("Ctrl+Alt+PrintScreen"), "Ctrl+Alt+PrtSc");
        assert_eq!(caps("Ctrl + Win + S"), "Ctrl+Super+S");
    }

    #[test]
    fn modifiers_alone_are_not_a_shortcut() {
        // Shift, Control, Alt and Super, left and right, and the layout switch.
        for keysym in [0xFFE1, 0xFFE3, 0xFFE9, 0xFFEB, 0xFFEC, 0xFE03, 0xFF7E] {
            assert!(is_modifier(keysym), "{keysym:#x}");
        }
        for keysym in [0x61, 0xFF1B, 0xFF08, 0xFFBE, 0xFF61] {
            assert!(!is_modifier(keysym), "{keysym:#x}");
        }
    }

    #[test]
    fn every_shortcut_has_a_row_and_a_command() {
        for (slot, switch) in SWITCHES.iter().enumerate() {
            assert_eq!(*switch, format!("--{}", hotkey::IDS[slot]));
            let mut settings = Settings::default();
            *slot_mut(&mut settings, slot) = "X".to_string();
            assert_eq!(slot_text(&settings, slot), "X");
        }
    }

    #[test]
    fn the_next_file_name_falls_back_to_the_usual_one() {
        assert!(example_name("shot").starts_with("shot"));
        assert!(example_name("  ").ends_with(".png"));
        assert!(example_name("  ").len() > ".png".len());
    }
}
