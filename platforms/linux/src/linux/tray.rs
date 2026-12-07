//! The tray icon: a StatusNotifierItem, with its menu as a `com.canonical.dbusmenu`.
//!
//! Both are objects on the session bus that the desktop's tray reads and draws itself: KDE
//! does, and so do Ubuntu's GNOME (through its AppIndicator extension), Cinnamon, Xfce and
//! the bars people run on wlroots compositors. Plain GNOME shows no tray icons at all, and
//! there Prism is used from its shortcuts, the launcher and the command line.
//!
//! The item is registered with whichever tray is running, and again whenever one starts, so
//! the icon comes back after the shell restarts or the extension is switched on.

use super::dbus;
use super::util::APP_NAME;
use gio::prelude::*;
use glib::{Variant, VariantTy};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub enum Choice {
    Region,
    Screen,
    Text,
    OpenFolder,
    Settings,
    Quit,
    /// A click on the icon itself.
    Activate,
}

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";

const INTERFACES: &str = r#"<node>
  <interface name="org.kde.StatusNotifierItem">
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="u" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconPixmap" type="a(iiay)" access="read"/>
    <property name="OverlayIconName" type="s" access="read"/>
    <property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionIconName" type="s" access="read"/>
    <property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionMovieName" type="s" access="read"/>
    <property name="IconThemePath" type="s" access="read"/>
    <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <property name="Menu" type="o" access="read"/>
    <method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
    <signal name="NewTitle"/>
    <signal name="NewIcon"/>
    <signal name="NewAttentionIcon"/>
    <signal name="NewOverlayIcon"/>
    <signal name="NewToolTip"/>
    <signal name="NewStatus"><arg type="s"/></signal>
  </interface>
  <interface name="com.canonical.dbusmenu">
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="IconThemePath" type="as" access="read"/>
    <method name="GetLayout">
      <arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/>
      <arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/>
    </method>
    <method name="GetGroupProperties">
      <arg type="ai" direction="in"/><arg type="as" direction="in"/>
      <arg type="a(ia{sv})" direction="out"/>
    </method>
    <method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
    <method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
    <method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
    <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/></method>
    <signal name="ItemsPropertiesUpdated"><arg type="a(ia{sv})"/><arg type="a(ias)"/></signal>
    <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
    <signal name="ItemActivationRequested"><arg type="i"/><arg type="u"/></signal>
  </interface>
</node>"#;

/// The menu, top to bottom, as on Windows. Each row's number is what the tray calls it by;
/// a row with no label is a line.
const ROWS: [(i32, &str); 8] = [
    (1, "Capture region"),
    (2, "Capture screen"),
    (3, "Copy text from screen"),
    (4, ""),
    (5, "Open screenshots folder"),
    (6, "Settings\u{2026}"),
    (7, ""),
    (8, "Quit Prism"),
];

fn choice(row: i32) -> Option<Choice> {
    Some(match row {
        1 => Choice::Region,
        2 => Choice::Screen,
        3 => Choice::Text,
        5 => Choice::OpenFolder,
        6 => Choice::Settings,
        8 => Choice::Quit,
        _ => return None,
    })
}

struct Inner {
    bus: gio::DBusConnection,
    tip: RefCell<String>,
    /// What starts a region, screen and text capture, shown beside them in the menu.
    hotkeys: RefCell<[String; 3]>,
    /// Counts the menu's changes, so the tray knows when what it has is old.
    revision: Cell<u32>,
    on_choice: Box<dyn Fn(Choice)>,
    objects: RefCell<Vec<gio::RegistrationId>>,
    /// Stops watching for a tray to start.
    unwatch: RefCell<Option<Box<dyn FnOnce()>>>,
}

pub struct Tray(Rc<Inner>);

/// Whether anything on this desktop draws tray icons right now.
pub fn shown() -> bool {
    dbus::session().is_some_and(|bus| {
        dbus::name_has_owner(&bus, WATCHER) && dbus::property(&bus, WATCHER, "/StatusNotifierWatcher", WATCHER, "IsStatusNotifierHostRegistered").and_then(|v| v.get::<bool>()).unwrap_or(true)
    })
}

/// Put Prism's icon in the tray, and keep it there for as long as the `Tray` is kept. `None`
/// if there's no session bus to offer it on.
pub fn add(tip: &str, hotkeys: [String; 3], on_choice: impl Fn(Choice) + 'static) -> Option<Tray> {
    let bus = dbus::session()?;
    let node = gio::DBusNodeInfo::for_xml(INTERFACES).ok()?;
    let inner = Rc::new(Inner {
        bus: bus.clone(),
        tip: RefCell::new(tip.to_string()),
        hotkeys: RefCell::new(hotkeys),
        revision: Cell::new(1),
        on_choice: Box::new(on_choice),
        objects: RefCell::default(),
        unwatch: RefCell::new(None),
    });

    let item = {
        let (for_calls, for_properties) = (inner.clone(), inner.clone());
        bus.register_object(ITEM_PATH, &node.lookup_interface(ITEM)?)
            .method_call(move |_, _, _, _, method, _, invocation| {
                invocation.return_value(None);
                // A click on the icon. A right click is the menu, which the tray draws.
                if matches!(method, "Activate" | "SecondaryActivate") {
                    (for_calls.on_choice)(Choice::Activate);
                }
            })
            .property(move |_, _, _, _, name| for_properties.item_property(name))
            .build()
            .ok()?
    };
    inner.objects.borrow_mut().push(item);
    let menu = {
        let for_calls = inner.clone();
        bus.register_object(MENU_PATH, &node.lookup_interface(MENU)?)
            .method_call(move |_, _, _, _, method, args, invocation| for_calls.menu_call(method, &args, invocation))
            .property(|_, _, _, _, name| match name {
                "Version" => 3u32.to_variant(),
                "TextDirection" => "ltr".to_variant(),
                "Status" => "normal".to_variant(),
                _ => Vec::<String>::new().to_variant(),
            })
            .build()
            .ok()?
    };
    inner.objects.borrow_mut().push(menu);

    // Tell the tray about the icon now, and again whenever a tray starts.
    let watching = gio::bus_watch_name_on_connection(
        &bus,
        WATCHER,
        gio::BusNameWatcherFlags::NONE,
        |bus, _, _| {
            let me = bus.unique_name().map(|n| n.to_string()).unwrap_or_default();
            bus.call(Some(WATCHER), "/StatusNotifierWatcher", WATCHER, "RegisterStatusNotifierItem", Some(&(me,).to_variant()), None, gio::DBusCallFlags::NONE, 5000, gio::Cancellable::NONE, |answer| {
                if let Err(e) = answer {
                    super::util::log(&format!("the tray wouldn't take the icon: {}", e.message()));
                }
            });
        },
        |_, _| {},
    );
    *inner.unwatch.borrow_mut() = Some(Box::new(move || gio::bus_unwatch_name(watching)));
    Some(Tray(inner))
}

impl Tray {
    /// The shortcuts changed: say so beside the menu's rows and in the tip.
    pub fn update(&self, tip: &str, hotkeys: [String; 3]) {
        let inner = &self.0;
        if *inner.tip.borrow() == tip && *inner.hotkeys.borrow() == hotkeys {
            return;
        }
        *inner.tip.borrow_mut() = tip.to_string();
        *inner.hotkeys.borrow_mut() = hotkeys;
        inner.revision.set(inner.revision.get() + 1);
        let _ = inner.bus.emit_signal(None, MENU_PATH, MENU, "LayoutUpdated", Some(&(inner.revision.get(), 0i32).to_variant()));
        let _ = inner.bus.emit_signal(None, ITEM_PATH, ITEM, "NewToolTip", None);
    }

    pub fn remove(self) {
        let inner = &self.0;
        if let Some(unwatch) = inner.unwatch.take() {
            unwatch();
        }
        // The tray is told the icon is going before its objects do.
        let _ = inner.bus.emit_signal(None, ITEM_PATH, ITEM, "NewStatus", Some(&("Passive",).to_variant()));
        for object in inner.objects.take() {
            let _ = inner.bus.unregister_object(object);
        }
        let _ = inner.bus.flush_sync(gio::Cancellable::NONE);
    }
}

/// Prism's icon at the sizes trays ask for, each as the spec has it: width, height, and the
/// pixels as alpha, red, green, blue with the colours not multiplied by the alpha.
fn icon_pixmaps() -> Variant {
    let one = |size: u32| {
        let icon = prism_core::icon::render_rgba(size);
        let argb: Vec<u8> = icon
            .pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.alpha(), c.red(), c.green(), c.blue()]
            })
            .collect();
        Variant::tuple_from_iter([(size as i32).to_variant(), (size as i32).to_variant(), Variant::array_from_fixed_array(&argb)])
    };
    Variant::array_from_iter_with_type(pixmap_type(), [16, 22, 24, 32, 48, 64].map(one))
}

fn pixmap_type() -> &'static VariantTy {
    VariantTy::new("(iiay)").expect("a valid type")
}

fn no_pixmaps() -> Variant {
    Variant::array_from_iter_with_type(pixmap_type(), std::iter::empty::<Variant>())
}

impl Inner {
    fn item_property(&self, name: &str) -> Variant {
        match name {
            "Category" => "ApplicationStatus".to_variant(),
            "Id" => "prism".to_variant(),
            "Title" => APP_NAME.to_variant(),
            "Status" => "Active".to_variant(),
            "WindowId" => 0u32.to_variant(),
            "IconPixmap" => icon_pixmaps(),
            "OverlayIconPixmap" | "AttentionIconPixmap" => no_pixmaps(),
            "ToolTip" => Variant::tuple_from_iter(["".to_variant(), no_pixmaps(), self.tip.borrow().to_variant(), "".to_variant()]),
            "ItemIsMenu" => false.to_variant(),
            "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH.to_string()).expect("a valid path").to_variant(),
            // The names of icons from a theme: Prism draws its own.
            _ => "".to_variant(),
        }
    }

    /// A row's properties, as the tray asks for them.
    fn row(&self, id: i32) -> Variant {
        let Some((_, label)) = ROWS.iter().find(|(row, _)| *row == id) else { return dbus::dict(&[]) };
        if label.is_empty() {
            return dbus::dict(&[("type", "separator".to_variant())]);
        }
        let key = self.hotkeys.borrow().get((id - 1) as usize).cloned().unwrap_or_default();
        // An underscore marks the letter to underline, and a doubled one is an underscore.
        let label = label.replace('_', "__");
        if key.is_empty() {
            return dbus::dict(&[("label", label.to_variant())]);
        }
        if super::session::is_desktop("KDE") {
            // KDE's menus have a column for shortcuts: "Ctrl+Alt+S" goes there as its keys.
            let keys: Vec<String> = key.split('+').map(|part| if part.eq_ignore_ascii_case("ctrl") { "Control".to_string() } else { part.to_string() }).collect();
            return dbus::dict(&[("label", label.to_variant()), ("shortcut", vec![keys].to_variant())]);
        }
        // Others draw only the label, so the shortcut goes at its end.
        dbus::dict(&[("label", format!("{label}\u{2003}{}", key.replace('_', "__")).to_variant())])
    }

    /// A row, or the whole menu for row 0, with what's under it.
    fn layout(&self, id: i32) -> Variant {
        let boxed = VariantTy::VARIANT;
        if id != 0 {
            return Variant::tuple_from_iter([id.to_variant(), self.row(id), Variant::array_from_iter_with_type(boxed, std::iter::empty::<Variant>())]);
        }
        let rows = ROWS.iter().map(|(row, _)| Variant::from_variant(&self.layout(*row)));
        Variant::tuple_from_iter([0i32.to_variant(), dbus::dict(&[("children-display", "submenu".to_variant())]), Variant::array_from_iter_with_type(boxed, rows)])
    }

    fn clicked(&self, id: i32, event: &str) {
        if event == "clicked"
            && let Some(choice) = choice(id)
        {
            (self.on_choice)(choice);
        }
    }

    fn menu_call(&self, method: &str, args: &Variant, invocation: gio::DBusMethodInvocation) {
        let no_numbers = || Vec::<i32>::new().to_variant();
        match method {
            "GetLayout" => {
                let parent = args.child_value(0).get::<i32>().unwrap_or(0);
                invocation.return_value(Some(&Variant::tuple_from_iter([self.revision.get().to_variant(), self.layout(parent)])));
            }
            "GetGroupProperties" => {
                let asked: Vec<i32> = args.child_value(0).get().unwrap_or_default();
                let ids: Vec<i32> = if asked.is_empty() { ROWS.iter().map(|(row, _)| *row).collect() } else { asked };
                let rows = ids.into_iter().map(|id| Variant::tuple_from_iter([id.to_variant(), self.row(id)]));
                let all = Variant::array_from_iter_with_type(VariantTy::new("(ia{sv})").expect("a valid type"), rows);
                invocation.return_value(Some(&Variant::tuple_from_iter([all])));
            }
            "GetProperty" => {
                let (id, name) = (args.child_value(0).get::<i32>().unwrap_or(0), args.child_value(1).get::<String>().unwrap_or_default());
                let value = glib::VariantDict::new(Some(&self.row(id))).lookup_value(&name, None).unwrap_or_else(|| "".to_variant());
                invocation.return_value(Some(&Variant::tuple_from_iter([Variant::from_variant(&value)])));
            }
            "Event" => {
                invocation.return_value(None);
                self.clicked(args.child_value(0).get::<i32>().unwrap_or(0), args.child_value(1).str().unwrap_or_default());
            }
            "EventGroup" => {
                invocation.return_value(Some(&Variant::tuple_from_iter([no_numbers()])));
                let events = args.child_value(0);
                for event in events.iter() {
                    self.clicked(event.child_value(0).get::<i32>().unwrap_or(0), event.child_value(1).str().unwrap_or_default());
                }
            }
            // Nothing in the menu changes as it opens.
            "AboutToShow" => invocation.return_value(Some(&(false,).to_variant())),
            "AboutToShowGroup" => invocation.return_value(Some(&Variant::tuple_from_iter([no_numbers(), no_numbers()]))),
            _ => invocation.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", "no such method"),
        }
    }
}
