//! What Prism's windows tell a screen reader.
//!
//! Prism draws its own controls, so Windows has nothing to describe them with unless Prism says
//! what's there. Each window publishes a small tree of what it's showing: a name, a role and a
//! place on the screen for every control. This module serves that tree through UI Automation,
//! which is what Narrator, NVDA, JAWS, Voice Access and testing tools read.
//!
//! The providers never touch a window's own state. They answer from the last tree published,
//! and when a client asks for something to be done (press this, turn that on) they post the
//! window a message and return, so the window does it in its own time, as it would a click.
//!
//! Nothing here costs anything until a client asks. A window builds its tree only once it has
//! been asked for one, and UI Automation's library is loaded on the first call into it (see
//! `build.rs`), which is never made before that.

// Windows' constants are matched on below by the names Windows gives them, and the methods of
// its interfaces are declared by theirs.
#![allow(non_upper_case_globals, non_snake_case)]

use prism_core::IRect;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use windows::Win32::Foundation::{E_FAIL, E_POINTER, HWND, LPARAM, LRESULT, RECT, S_OK, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARENUM, VARIANT, VT_I4, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::{
    HeadingLevel2, IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderSimple, ISelectionProvider, ISelectionProvider_Impl, IToggleProvider,
    IToggleProvider_Impl, IValueProvider, IValueProvider_Impl, NavigateDirection, NavigateDirection_FirstChild, NavigateDirection_LastChild,
    NavigateDirection_NextSibling, NavigateDirection_Parent, NavigateDirection_PreviousSibling, NotificationKind_Other,
    NotificationProcessing_ImportantMostRecent, ProviderOptions, ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading,
    StructureChangeType_ChildrenInvalidated, ToggleState, ToggleState_Off, ToggleState_On, UIA_AcceleratorKeyPropertyId,
    UIA_AutomationFocusChangedEventId, UIA_AutomationIdPropertyId, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE,
    UIA_E_ELEMENTNOTENABLED, UIA_E_INVALIDOPERATION, UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_HasKeyboardFocusPropertyId,
    UIA_HeadingLevelPropertyId, UIA_HelpTextPropertyId, UIA_InvokePatternId, UIA_IsContentElementPropertyId, UIA_IsControlElementPropertyId,
    UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_LocalizedControlTypePropertyId, UIA_NamePropertyId,
    UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_RadioButtonControlTypeId, UIA_SelectionItem_ElementSelectedEventId, UIA_SelectionItemPatternId,
    UIA_SelectionPatternId, UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ValuePatternId, UIA_ValueValuePropertyId, UiaAppendRuntimeId, UiaClientsAreListening,
    UiaHostProviderFromHwnd, UiaRaiseAutomationEvent, UiaRaiseAutomationPropertyChangedEvent, UiaRaiseNotificationEvent,
    UiaRaiseStructureChangedEvent, UiaRect, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, PostMessageW, SPI_GETSCREENREADER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW, WM_APP,
};
use windows::core::{BOOL, BSTR, Error, HRESULT, IUnknown, IUnknown_Vtbl, IUnknownImpl, Interface, PCWSTR, Result, implement, interface};

/// Posted to a window when a client asks for something to be done. `wparam` is which of the
/// `ACT_` things. `lparam` is the node's id, or for [`ACT_SET_VALUE`] the ticket to give
/// [`take_value`].
pub const WM_A11Y_ACT: u32 = WM_APP + 0x70;
/// Press it: a button is pressed, a switch flipped, a choice or tab chosen.
pub const ACT_INVOKE: u32 = 1;
/// Give it the keyboard focus.
pub const ACT_FOCUS: u32 = 2;
/// A client has asked about this window for the first time: publish what it's showing, and
/// keep publishing as it changes.
pub const ACT_SYNC: u32 = 3;
/// Set a text box's text to what [`take_value`] gives.
pub const ACT_SET_VALUE: u32 = 4;

/// The first Windows 10 with notification events (version 1709).
const NOTIFICATIONS_SINCE: u32 = 16299;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Button,
    /// An on/off switch, and whether it's on.
    Switch(bool),
    /// One of a set of which one is chosen, and whether it's this one.
    Choice(bool),
    /// The tab for a page, and whether that page is showing.
    Tab(bool),
    /// A text box. Its text is the node's `value`.
    Edit,
    Text,
    Heading,
    /// Holds the nodes that give it as their parent, such as the choices of one setting.
    Group,
    /// Holds tabs.
    Tabs,
}

impl Role {
    /// The same kind of thing, whatever state it's in.
    fn same_kind(self, other: Role) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

/// One thing in a window, as a screen reader hears it.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Stays the same for as long as the thing is the same thing, however the window changes
    /// around it.
    pub id: i32,
    /// The group this is inside, or `None` at the top of the window.
    pub parent: Option<i32>,
    pub role: Role,
    pub name: String,
    /// Read after the name: what it's for.
    pub help: String,
    /// What it holds or shows, apart from its name: a text box's text.
    pub value: Option<String>,
    /// The keys that do the same, as "Ctrl+S".
    pub keys: String,
    /// On the screen, in pixels.
    pub rect: IRect,
    pub enabled: bool,
    /// Scrolled out of view.
    pub offscreen: bool,
}

impl Node {
    pub fn new(id: i32, role: Role, name: impl Into<String>, rect: IRect) -> Node {
        Node { id, parent: None, role, name: name.into(), help: String::new(), value: None, keys: String::new(), rect, enabled: true, offscreen: false }
    }

    pub fn inside(mut self, parent: i32) -> Node {
        self.parent = Some(parent);
        self
    }

    pub fn help(mut self, help: impl Into<String>) -> Node {
        self.help = help.into();
        self
    }

    pub fn value(mut self, value: impl Into<String>) -> Node {
        self.value = Some(value.into());
        self
    }

    pub fn keys(mut self, keys: impl Into<String>) -> Node {
        self.keys = keys.into();
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Node {
        self.enabled = enabled;
        self
    }

    pub fn offscreen(mut self, offscreen: bool) -> Node {
        self.offscreen = offscreen;
        self
    }
}

/// Everything a window is showing. Nodes are in reading order; a node inside a group comes
/// after it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    /// The window's name.
    pub name: String,
    /// Read after the name: how to use the window.
    pub help: String,
    pub nodes: Vec<Node>,
    /// The keyboard moves among these things: Tab and the arrow keys take the focus from one to
    /// another, as in Settings. Not so for the capture toolbar, whose keys act whatever the
    /// pointer is over, or for a popup, which never has the keyboard at all.
    pub keyboard: bool,
    /// The node with the keyboard focus, when the window has it.
    pub focus: Option<i32>,
}

/// A way to step from one thing to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Parent,
    Next,
    Previous,
    First,
    Last,
}

/// Where a step lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Window,
    Node(i32),
}

impl Tree {
    fn node(&self, id: i32) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    fn children(&self, parent: Option<i32>) -> impl DoubleEndedIterator<Item = &Node> {
        self.nodes.iter().filter(move |n| n.parent == parent)
    }

    /// Where `step` leads from the node `from`, or from the window itself for `None`. `None`
    /// when there's nothing that way. The window's own parent and siblings are Windows' to say.
    fn go(&self, from: Option<i32>, step: Step) -> Option<Place> {
        let Some(id) = from else {
            return match step {
                Step::First => self.children(None).next().map(|n| Place::Node(n.id)),
                Step::Last => self.children(None).next_back().map(|n| Place::Node(n.id)),
                _ => None,
            };
        };
        let node = self.node(id)?;
        match step {
            Step::Parent => Some(node.parent.filter(|p| self.node(*p).is_some()).map_or(Place::Window, Place::Node)),
            Step::Next => self.children(node.parent).skip_while(|n| n.id != id).nth(1).map(|n| Place::Node(n.id)),
            Step::Previous => self.children(node.parent).rev().skip_while(|n| n.id != id).nth(1).map(|n| Place::Node(n.id)),
            Step::First => self.children(Some(id)).next().map(|n| Place::Node(n.id)),
            Step::Last => self.children(Some(id)).next_back().map(|n| Place::Node(n.id)),
        }
    }

    /// For something that holds choices or tabs, the one that's chosen, if one is. `None` for
    /// anything else.
    fn chosen(&self, holder: i32) -> Option<Option<i32>> {
        let mut choices = self.children(Some(holder)).filter(|n| matches!(n.role, Role::Choice(_) | Role::Tab(_))).peekable();
        choices.peek()?;
        Some(choices.find(|n| matches!(n.role, Role::Choice(true) | Role::Tab(true))).map(|n| n.id))
    }

    /// Whether the keyboard focus can be on `node`: what a client is told, and what it's held
    /// to when it asks for the focus to be put there.
    fn takes_focus(&self, node: &Node) -> bool {
        self.keyboard
            && node.enabled
            && match node.role {
                Role::Button | Role::Switch(_) | Role::Edit => true,
                // A set of choices or tabs is one stop for the keyboard, and the focus within
                // it is on the one chosen: the arrow keys move the choice and the focus together.
                Role::Choice(chosen) | Role::Tab(chosen) => chosen,
                Role::Text | Role::Heading | Role::Group | Role::Tabs => false,
            }
    }

    /// The node at a point on the screen: the thing itself rather than the group it's in.
    fn at(&self, x: i32, y: i32) -> Option<i32> {
        let under = |n: &&Node| !n.offscreen && n.rect.contains(x, y);
        let holder = |n: &&Node| matches!(n.role, Role::Group | Role::Tabs);
        self.nodes.iter().rev().filter(under).find(|n| !holder(n)).or_else(|| self.nodes.iter().rev().filter(under).find(holder)).map(|n| n.id)
    }
}

/// What a client should be told when a window goes from showing one tree to another.
#[derive(Clone, Debug, PartialEq)]
enum Change {
    /// Things came, went or moved: look at the window again.
    Structure,
    Focus(i32),
    Toggled(i32, bool),
    Selected(i32),
    Named(i32, String, String),
    Valued(i32, String, String),
}

fn changes(old: &Tree, new: &Tree) -> Vec<Change> {
    let mut found = Vec::new();
    let shape = |t: &Tree| t.nodes.iter().map(|n| (n.id, n.parent, std::mem::discriminant(&n.role))).collect::<Vec<_>>();
    if shape(old) != shape(new) {
        found.push(Change::Structure);
    }
    for now in &new.nodes {
        let Some(was) = old.node(now.id).filter(|was| was.role.same_kind(now.role)) else { continue };
        match (was.role, now.role) {
            (Role::Switch(a), Role::Switch(b)) if a != b => found.push(Change::Toggled(now.id, b)),
            (Role::Choice(false), Role::Choice(true)) | (Role::Tab(false), Role::Tab(true)) => found.push(Change::Selected(now.id)),
            _ => {}
        }
        if was.name != now.name {
            found.push(Change::Named(now.id, was.name.clone(), now.name.clone()));
        }
        if was.value != now.value {
            found.push(Change::Valued(now.id, was.value.clone().unwrap_or_default(), now.value.clone().unwrap_or_default()));
        }
    }
    // Last, so that it's read after what changed on the way to it.
    if let Some(focus) = new.focus.filter(|f| old.focus != Some(*f) && new.node(*f).is_some()) {
        found.push(Change::Focus(focus));
    }
    found
}

// --- The windows -------------------------------------------------------------------------------

struct Window {
    /// Which window this is, of all those Prism has had. Windows hands a closed window's handle
    /// out again, and a client can still be holding something from the window that had it before.
    serial: u32,
    tree: Rc<Tree>,
    /// The provider for the window itself, once one has been made.
    root: Option<IRawElementProviderSimple>,
    /// A client has asked about this window.
    asked: bool,
}

impl Default for Window {
    fn default() -> Window {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        Window { serial: NEXT.fetch_add(1, Ordering::Relaxed), tree: Rc::default(), root: None, asked: false }
    }
}

/// The window a provider speaks for: its handle, and which of the windows to have had that handle
/// it is. A provider for a window that has closed finds nothing, even once the handle is in use
/// again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Of {
    hwnd: isize,
    serial: u32,
}

thread_local! {
    /// The windows of this thread, by handle. Windows and their providers live on the thread
    /// with the message loop, and UI Automation calls the providers there.
    static WINDOWS: RefCell<HashMap<isize, Window>> = RefCell::new(HashMap::new());
}

/// A client has asked about one of Prism's windows since it started.
static CLIENT_SEEN: AtomicBool = AtomicBool::new(false);

/// Text a client has set for a text box, waiting for its window to take it.
struct Waiting {
    /// Carried by the message that tells the window to take this text, and by no other.
    ticket: i32,
    hwnd: isize,
    node: i32,
    text: String,
}

static VALUES: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());

/// How many texts can wait at once. A window takes each as its message arrives, so more than
/// a few waiting means messages that aren't coming, and the oldest gives way.
const VALUES_KEPT: usize = 16;

fn key(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

fn handle(key: isize) -> HWND {
    HWND(key as *mut _)
}

/// What `window` is showing, unless it has closed.
fn tree_of(window: Of) -> Option<Rc<Tree>> {
    WINDOWS.try_with(|w| w.try_borrow().ok()?.get(&window.hwnd).filter(|w| w.serial == window.serial).map(|w| w.tree.clone())).ok().flatten()
}

fn root_of(key: isize) -> Option<IRawElementProviderSimple> {
    WINDOWS
        .try_with(|w| {
            let mut windows = w.try_borrow_mut().ok()?;
            let window = windows.entry(key).or_default();
            let of = Of { hwnd: key, serial: window.serial };
            Some(window.root.get_or_insert_with(|| simple(Root { of }.into())).clone())
        })
        .ok()
        .flatten()
}

fn item(of: Of, id: i32) -> IRawElementProviderSimple {
    simple(Item { of, id }.into())
}

/// Whether a client has asked about `hwnd`, so that it's worth publishing what it shows.
pub fn listening(hwnd: HWND) -> bool {
    WINDOWS.try_with(|w| w.try_borrow().is_ok_and(|w| w.get(&key(hwnd)).is_some_and(|w| w.asked))).unwrap_or(false)
}

/// Whether anything is there to hear an event. Asked without loading UI Automation unless
/// there's a sign that something is: a client that has already called, or a screen reader
/// saying it's running.
fn heard() -> bool {
    let screen_reader = || {
        let mut on = BOOL(0);
        unsafe { SystemParametersInfoW(SPI_GETSCREENREADER, 0, Some(&mut on as *mut BOOL as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok() && on.as_bool()
    };
    (CLIENT_SEEN.load(Ordering::Relaxed) || screen_reader()) && unsafe { UiaClientsAreListening() }.as_bool()
}

/// What `hwnd` is showing now. Clients that have asked about the window are told what changed
/// since the last time; publishing the same again does nothing.
pub fn publish(hwnd: HWND, tree: Tree) {
    let key = key(hwnd);
    let replaced = WINDOWS.try_with(|w| {
        let mut windows = w.try_borrow_mut().ok()?;
        let window = windows.entry(key).or_default();
        if *window.tree == tree {
            return None;
        }
        let new = Rc::new(tree);
        let old = std::mem::replace(&mut window.tree, new.clone());
        window.asked.then_some((Of { hwnd: key, serial: window.serial }, old, new))
    });
    // Nothing of this module is held while the events go out: raising one can call straight
    // back into the providers.
    let Ok(Some((of, old, new))) = replaced else { return };
    if !unsafe { UiaClientsAreListening() }.as_bool() {
        return;
    }
    let focused = unsafe { GetFocus() } == hwnd;
    for change in changes(&old, &new) {
        raise(of, change, focused);
    }
}

fn raise(of: Of, change: Change, focused: bool) {
    let state = |on: bool| VARIANT::from(if on { ToggleState_On.0 } else { ToggleState_Off.0 });
    unsafe {
        let _ = match change {
            Change::Structure => match root_of(of.hwnd) {
                Some(root) => UiaRaiseStructureChangedEvent(&root, StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0),
                None => Ok(()),
            },
            Change::Focus(id) if focused => UiaRaiseAutomationEvent(&item(of, id), UIA_AutomationFocusChangedEventId),
            Change::Focus(_) => Ok(()),
            Change::Toggled(id, on) => UiaRaiseAutomationPropertyChangedEvent(&item(of, id), UIA_ToggleToggleStatePropertyId, &state(!on), &state(on)),
            Change::Selected(id) => UiaRaiseAutomationEvent(&item(of, id), UIA_SelectionItem_ElementSelectedEventId),
            Change::Named(id, was, now) => {
                UiaRaiseAutomationPropertyChangedEvent(&item(of, id), UIA_NamePropertyId, &VARIANT::from(was.as_str()), &VARIANT::from(now.as_str()))
            }
            Change::Valued(id, was, now) => {
                UiaRaiseAutomationPropertyChangedEvent(&item(of, id), UIA_ValueValuePropertyId, &VARIANT::from(was.as_str()), &VARIANT::from(now.as_str()))
            }
        };
    }
}

/// Have a screen reader say `text`, as coming from `hwnd`: something that happened which the
/// focus doesn't show, such as a setting being saved or a popup appearing.
pub fn announce(hwnd: HWND, text: &str) {
    if text.is_empty() || crate::system::windows_build() < NOTIFICATIONS_SINCE || !heard() {
        return;
    }
    let Some(root) = root_of(key(hwnd)) else { return };
    unsafe {
        let _ = UiaRaiseNotificationEvent(&root, NotificationKind_Other, NotificationProcessing_ImportantMostRecent, &BSTR::from(text), &BSTR::from("Prism"));
    }
}

/// Answer WM_GETOBJECT. `None` when it isn't UI Automation asking, and the message should go
/// on to `DefWindowProcW`.
///
/// A window can publish what it's showing before the first answer, as Settings does, so the
/// client has something to read straight away. One that doesn't is answered as an empty window
/// until [`ACT_SYNC`] arrives, which is posted the first time a client asks: the capture toolbar
/// and the popups publish then, and the client is told to look again.
pub fn on_get_object(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    // The object asked for is a 32-bit number, whatever else the message carries.
    if lparam.0 as i32 != UiaRootObjectId {
        return None;
    }
    let key = key(hwnd);
    let root = root_of(key)?;
    let first = WINDOWS.try_with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.get_mut(&key).map(|w| !std::mem::replace(&mut w.asked, true)))).ok().flatten();
    CLIENT_SEEN.store(true, Ordering::Relaxed);
    if first == Some(true) {
        post(key, ACT_SYNC, 0);
    }
    Some(unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &root) })
}

/// The window is closing: its tree is dropped, and anything a client still holds for it says
/// the element has gone.
pub fn forget(hwnd: HWND) {
    let key = key(hwnd);
    let window = WINDOWS.try_with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.remove(&key))).ok().flatten();
    if window.is_some_and(|w| w.asked) {
        // How UI Automation is told that a window which gave it providers is going.
        unsafe {
            UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
        }
    }
    values().retain(|waiting| waiting.hwnd != key);
}

/// Keep `text` for the text box `node` of `hwnd` until the window takes it. Gives the ticket
/// to send the window.
fn leave_value(hwnd: isize, node: i32, text: String) -> i32 {
    static NEXT: AtomicI32 = AtomicI32::new(1);
    let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut values = values();
    if values.len() >= VALUES_KEPT {
        values.remove(0);
    }
    values.push(Waiting { ticket, hwnd, node, text });
    ticket
}

/// The text box and the text for the [`ACT_SET_VALUE`] that just arrived for `hwnd` carrying
/// `ticket`. Taken whatever the window then does with it, so nothing stays behind to be
/// mistaken for a later one.
pub fn take_value(hwnd: HWND, ticket: i32) -> Option<(i32, String)> {
    let mut values = values();
    let at = values.iter().position(|waiting| waiting.hwnd == key(hwnd) && waiting.ticket == ticket)?;
    let waiting = values.remove(at);
    Some((waiting.node, waiting.text))
}

fn values() -> std::sync::MutexGuard<'static, Vec<Waiting>> {
    VALUES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn post(key: isize, action: u32, id: i32) -> bool {
    unsafe { PostMessageW(Some(handle(key)), WM_A11Y_ACT, WPARAM(action as usize), LPARAM(id as isize)) }.is_ok()
}

// --- The providers -----------------------------------------------------------------------------
//
// Four of UI Automation's provider interfaces are declared here by hand rather than taken from
// the `windows` crate. UI Automation asks all the time for things there may be none of: the
// next sibling of the last thing in a window, a pattern a control doesn't have. The answer to
// that is success with a null pointer, and COM requires the pointer to be written. The crate's
// version of these interfaces only writes an output when a method returns `Ok`, and `Ok` can't
// hold a null, so "nothing" would be reported as success with the caller's slot left as it
// was. Declared here, each output is this module's to write, and it always is.

/// Providers answer on the thread that made them, which is the one that owns the trees. They
/// say so twice over: here, and by not being agile (see `Root` and `Item`), so a call from any
/// other thread is brought to this one by COM instead of arriving where there's nothing to read.
const OPTIONS: ProviderOptions = ProviderOptions(ProviderOptions_ServerSideProvider.0 | ProviderOptions_UseComThreading.0);

/// `IRawElementProviderSimple`.
#[interface("d6dd68d1-86fd-4332-8666-9abedea2d24c")]
unsafe trait IRawSimple: IUnknown {
    unsafe fn ProviderOptions(&self, out: *mut ProviderOptions) -> HRESULT;
    unsafe fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT;
    unsafe fn GetPropertyValue(&self, property: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT;
    unsafe fn HostRawElementProvider(&self, out: *mut *mut c_void) -> HRESULT;
}

/// `IRawElementProviderFragment`.
#[interface("f7063da8-8359-439c-9297-bbc5299a7d87")]
unsafe trait IRawFragment: IUnknown {
    unsafe fn Navigate(&self, direction: NavigateDirection, out: *mut *mut c_void) -> HRESULT;
    unsafe fn GetRuntimeId(&self, out: *mut *mut SAFEARRAY) -> HRESULT;
    unsafe fn BoundingRectangle(&self, out: *mut UiaRect) -> HRESULT;
    unsafe fn GetEmbeddedFragmentRoots(&self, out: *mut *mut SAFEARRAY) -> HRESULT;
    unsafe fn SetFocus(&self) -> HRESULT;
    unsafe fn FragmentRoot(&self, out: *mut *mut c_void) -> HRESULT;
}

/// `IRawElementProviderFragmentRoot`.
#[interface("620ce2a5-ab8f-40a9-86cb-de3c75599b58")]
unsafe trait IRawFragmentRoot: IUnknown {
    unsafe fn ElementProviderFromPoint(&self, x: f64, y: f64, out: *mut *mut c_void) -> HRESULT;
    unsafe fn GetFocus(&self, out: *mut *mut c_void) -> HRESULT;
}

/// `ISelectionItemProvider`.
#[interface("2acad808-b2d4-452d-a407-91ff1ad167b2")]
unsafe trait IRawSelectionItem: IUnknown {
    unsafe fn Select(&self) -> HRESULT;
    unsafe fn AddToSelection(&self) -> HRESULT;
    unsafe fn RemoveFromSelection(&self) -> HRESULT;
    unsafe fn IsSelected(&self, out: *mut BOOL) -> HRESULT;
    unsafe fn SelectionContainer(&self, out: *mut *mut c_void) -> HRESULT;
}

/// The same provider under the name the `windows` crate gives the interface, for that crate's
/// functions to take.
fn simple(provider: IRawSimple) -> IRawElementProviderSimple {
    // The two are one interface: the same identifier, the same methods in the same order.
    unsafe { IRawElementProviderSimple::from_raw(provider.into_raw()) }
}

/// The window or the thing has gone.
fn gone() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

fn disabled() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32))
}

/// It's there, and this can't be done to it.
fn not_possible() -> Error {
    Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32))
}

/// Work out a provider's answer. Windows calls the providers, and a panic can't cross back into
/// it: Rust would end Prism on the spot. One that happens in here is written to the crash file
/// like any other, the client is told the call failed, and the message loop says so to the
/// user once this call is over (`crash::report_caught`).
fn answer<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    crate::crash::guard(work).unwrap_or_else(|| Err(Error::from_hresult(E_FAIL)))
}

/// Answer with an interface, or with none. The caller's slot is written first, with null,
/// whatever was in it, so that neither "none" nor a failure leaves something there that could
/// be taken for a pointer.
unsafe fn give<T: Interface>(out: *mut *mut c_void, work: impl FnOnce() -> Result<Option<T>>) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(std::ptr::null_mut()) };
    match answer(work) {
        Ok(Some(it)) => {
            // The caller takes over this hold on it.
            unsafe { out.write(it.into_raw()) };
            S_OK
        }
        Ok(None) => S_OK,
        Err(e) => e.code(),
    }
}

/// Answer with a plain value. The caller's slot is `empty` unless the answer is given.
unsafe fn put<T>(out: *mut T, empty: T, work: impl FnOnce() -> Result<T>) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write(empty) };
    match answer(work) {
        Ok(value) => {
            unsafe { out.write(value) };
            S_OK
        }
        Err(e) => e.code(),
    }
}

/// Answer something that gives nothing back.
fn done(work: impl FnOnce() -> Result<()>) -> HRESULT {
    match answer(work) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

fn step(direction: NavigateDirection) -> Option<Step> {
    match direction {
        NavigateDirection_Parent => Some(Step::Parent),
        NavigateDirection_NextSibling => Some(Step::Next),
        NavigateDirection_PreviousSibling => Some(Step::Previous),
        NavigateDirection_FirstChild => Some(Step::First),
        NavigateDirection_LastChild => Some(Step::Last),
        _ => None,
    }
}

fn text(text: &str) -> VARIANT {
    if text.is_empty() { VARIANT::default() } else { VARIANT::from(text) }
}

fn uia_rect(r: IRect) -> UiaRect {
    UiaRect { left: r.x as f64, top: r.y as f64, width: r.w as f64, height: r.h as f64 }
}

fn has_focus(key: isize) -> bool {
    unsafe { GetFocus() == handle(key) }
}

/// A vector for Windows to take away, of `len` things of the kind `of`.
unsafe fn vector(of: VARENUM, len: usize) -> Result<*mut SAFEARRAY> {
    let array = unsafe { SafeArrayCreateVector(of, 0, len as u32) };
    // Out of memory.
    if array.is_null() { Err(Error::from_hresult(HRESULT(0x8007_000E_u32 as i32))) } else { Ok(array) }
}

/// The window itself: its name, and the way in to what it shows. Windows supplies the rest,
/// as it does for any window. Not agile: see [`OPTIONS`].
#[implement(IRawSimple, IRawFragment, IRawFragmentRoot, Agile = false)]
struct Root {
    of: Of,
}

impl IRawSimple_Impl for Root_Impl {
    unsafe fn ProviderOptions(&self, out: *mut ProviderOptions) -> HRESULT {
        unsafe { put(out, ProviderOptions(0), || Ok(OPTIONS)) }
    }

    unsafe fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT {
        unsafe { give::<IUnknown>(out, || Ok(None)) }
    }

    unsafe fn GetPropertyValue(&self, property: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT {
        unsafe {
            put(out, VARIANT::default(), || {
                let tree = tree_of(self.of).ok_or_else(gone)?;
                Ok(match property {
                    UIA_NamePropertyId => text(&tree.name),
                    UIA_HelpTextPropertyId => text(&tree.help),
                    // The focus is on the window itself only while nothing inside it has it.
                    UIA_HasKeyboardFocusPropertyId => VARIANT::from(tree.focus.is_none() && has_focus(self.of.hwnd)),
                    _ => VARIANT::default(),
                })
            })
        }
    }

    unsafe fn HostRawElementProvider(&self, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            give(out, || {
                // Not once the window has closed: its handle may be another window's by now.
                tree_of(self.of).ok_or_else(gone)?;
                UiaHostProviderFromHwnd(handle(self.of.hwnd)).map(Some)
            })
        }
    }
}

impl IRawFragment_Impl for Root_Impl {
    unsafe fn Navigate(&self, direction: NavigateDirection, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            give::<IRawFragment>(out, || {
                let tree = tree_of(self.of).ok_or_else(gone)?;
                // Only down, into the window: its own parent and siblings are Windows' to say.
                Ok(match step(direction).and_then(|step| tree.go(None, step)) {
                    Some(Place::Node(id)) => Some(Item { of: self.of, id }.into()),
                    _ => None,
                })
            })
        }
    }

    unsafe fn GetRuntimeId(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        // None of its own: Windows gives the window its id.
        unsafe { put(out, std::ptr::null_mut(), || Ok(std::ptr::null_mut())) }
    }

    unsafe fn BoundingRectangle(&self, out: *mut UiaRect) -> HRESULT {
        unsafe {
            put(out, UiaRect::default(), || {
                tree_of(self.of).ok_or_else(gone)?;
                let mut r = RECT::default();
                GetWindowRect(handle(self.of.hwnd), &mut r).map_err(|_| gone())?;
                Ok(UiaRect { left: r.left as f64, top: r.top as f64, width: (r.right - r.left) as f64, height: (r.bottom - r.top) as f64 })
            })
        }
    }

    unsafe fn GetEmbeddedFragmentRoots(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        unsafe { put(out, std::ptr::null_mut(), || Ok(std::ptr::null_mut())) }
    }

    unsafe fn SetFocus(&self) -> HRESULT {
        S_OK
    }

    unsafe fn FragmentRoot(&self, out: *mut *mut c_void) -> HRESULT {
        unsafe { give(out, || Ok(Some(self.to_object().to_interface::<IRawFragmentRoot>()))) }
    }
}

impl IRawFragmentRoot_Impl for Root_Impl {
    unsafe fn ElementProviderFromPoint(&self, x: f64, y: f64, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            give::<IRawFragment>(out, || {
                let tree = tree_of(self.of).ok_or_else(gone)?;
                Ok(Some(match tree.at(x.round() as i32, y.round() as i32) {
                    Some(id) => Item { of: self.of, id }.into(),
                    None => self.to_object().to_interface(),
                }))
            })
        }
    }

    unsafe fn GetFocus(&self, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            give::<IRawFragment>(out, || {
                let tree = tree_of(self.of).ok_or_else(gone)?;
                Ok(tree.focus.filter(|id| tree.node(*id).is_some()).map(|id| Item { of: self.of, id }.into()))
            })
        }
    }
}

/// One thing in a window. It holds no more than which, and looks itself up in the window's
/// tree each time it's asked, so it can't say anything out of date and outlives the window
/// safely. Not agile: see [`OPTIONS`].
#[implement(IRawSimple, IRawFragment, IRawSelectionItem, IInvokeProvider, IToggleProvider, ISelectionProvider, IValueProvider, Agile = false)]
struct Item {
    of: Of,
    id: i32,
}

impl Item {
    /// Read this thing's node. An error if it, or its window, has gone.
    fn read<R>(&self, read: impl FnOnce(&Tree, &Node) -> R) -> Result<R> {
        answer(|| {
            let tree = tree_of(self.of).ok_or_else(gone)?;
            let node = tree.node(self.id).ok_or_else(gone)?;
            Ok(read(&tree, node))
        })
    }

    /// Ask the window to do `action` to this thing, if it's there and can be acted on.
    fn ask(&self, action: u32) -> Result<()> {
        if !self.read(|_, node| node.enabled)? {
            return Err(disabled());
        }
        if post(self.of.hwnd, action, self.id) { Ok(()) } else { Err(gone()) }
    }

    fn property(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let focused = has_focus(self.of.hwnd);
        self.read(|tree, node| match property {
            UIA_ControlTypePropertyId => VARIANT::from(
                match node.role {
                    Role::Button | Role::Switch(_) => UIA_ButtonControlTypeId,
                    Role::Choice(_) => UIA_RadioButtonControlTypeId,
                    Role::Tab(_) => UIA_TabItemControlTypeId,
                    Role::Edit => UIA_EditControlTypeId,
                    Role::Text | Role::Heading => UIA_TextControlTypeId,
                    Role::Group => UIA_GroupControlTypeId,
                    Role::Tabs => UIA_TabControlTypeId,
                }
                .0,
            ),
            // As the switches in Windows' own Settings are read.
            UIA_LocalizedControlTypePropertyId if matches!(node.role, Role::Switch(_)) => VARIANT::from("toggle switch"),
            UIA_NamePropertyId => text(&node.name),
            UIA_HelpTextPropertyId => text(&node.help),
            UIA_AcceleratorKeyPropertyId => text(&node.keys),
            UIA_AutomationIdPropertyId => VARIANT::from(node.id.to_string().as_str()),
            UIA_IsEnabledPropertyId => VARIANT::from(node.enabled),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(tree.takes_focus(node)),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(focused && tree.focus == Some(node.id)),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
            UIA_IsOffscreenPropertyId => VARIANT::from(node.offscreen),
            UIA_HeadingLevelPropertyId if node.role == Role::Heading => VARIANT::from(HeadingLevel2.0),
            _ => VARIANT::default(),
        })
    }
}

impl IRawSimple_Impl for Item_Impl {
    unsafe fn ProviderOptions(&self, out: *mut ProviderOptions) -> HRESULT {
        unsafe { put(out, ProviderOptions(0), || Ok(OPTIONS)) }
    }

    unsafe fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            give::<IUnknown>(out, || {
                let (role, valued, holds_choices) = self.read(|tree, node| (node.role, node.value.is_some(), tree.chosen(node.id).is_some()))?;
                let offered = match pattern {
                    // A text box takes this too: it's what opens the box for typing, as Enter or
                    // a click on it does.
                    UIA_InvokePatternId => matches!(role, Role::Button | Role::Edit),
                    UIA_TogglePatternId => matches!(role, Role::Switch(_)),
                    UIA_SelectionItemPatternId => matches!(role, Role::Choice(_) | Role::Tab(_)),
                    UIA_SelectionPatternId => holds_choices,
                    UIA_ValuePatternId => valued,
                    _ => false,
                };
                if !offered {
                    return Ok(None);
                }
                let this = self.to_object();
                Ok(Some(match pattern {
                    UIA_InvokePatternId => this.to_interface::<IInvokeProvider>().into(),
                    UIA_TogglePatternId => this.to_interface::<IToggleProvider>().into(),
                    UIA_SelectionItemPatternId => this.to_interface::<IRawSelectionItem>().into(),
                    UIA_SelectionPatternId => this.to_interface::<ISelectionProvider>().into(),
                    _ => this.to_interface::<IValueProvider>().into(),
                }))
            })
        }
    }

    unsafe fn GetPropertyValue(&self, property: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT {
        unsafe { put(out, VARIANT::default(), || self.property(property)) }
    }

    unsafe fn HostRawElementProvider(&self, out: *mut *mut c_void) -> HRESULT {
        // Only the window has one.
        unsafe { give::<IUnknown>(out, || Ok(None)) }
    }
}

impl IRawFragment_Impl for Item_Impl {
    unsafe fn Navigate(&self, direction: NavigateDirection, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            give::<IRawFragment>(out, || {
                let place = self.read(|tree, node| step(direction).and_then(|step| tree.go(Some(node.id), step)))?;
                Ok(match place {
                    Some(Place::Node(id)) => Some(Item { of: self.of, id }.into()),
                    Some(Place::Window) => Some(Root { of: self.of }.into()),
                    None => None,
                })
            })
        }
    }

    unsafe fn GetRuntimeId(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        unsafe {
            put(out, std::ptr::null_mut(), || {
                // Unique within the window, which is all Windows asks: it puts the window's id
                // in front.
                let id = [UiaAppendRuntimeId as i32, self.id];
                let array = vector(VT_I4, id.len())?;
                for (i, part) in id.iter().enumerate() {
                    SafeArrayPutElement(array, &(i as i32), part as *const i32 as *const _)?;
                }
                Ok(array)
            })
        }
    }

    unsafe fn BoundingRectangle(&self, out: *mut UiaRect) -> HRESULT {
        unsafe { put(out, UiaRect::default(), || self.read(|_, node| uia_rect(node.rect))) }
    }

    unsafe fn GetEmbeddedFragmentRoots(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        unsafe { put(out, std::ptr::null_mut(), || Ok(std::ptr::null_mut())) }
    }

    unsafe fn SetFocus(&self) -> HRESULT {
        done(|| {
            // Only what says it takes the focus is given it: see `Tree::takes_focus`.
            if !self.read(|tree, node| tree.takes_focus(node))? {
                return Err(not_possible());
            }
            self.ask(ACT_FOCUS)
        })
    }

    unsafe fn FragmentRoot(&self, out: *mut *mut c_void) -> HRESULT {
        unsafe { give::<IRawFragmentRoot>(out, || Ok(Some(Root { of: self.of }.into()))) }
    }
}

impl IInvokeProvider_Impl for Item_Impl {
    fn Invoke(&self) -> Result<()> {
        self.ask(ACT_INVOKE)
    }
}

impl IToggleProvider_Impl for Item_Impl {
    fn Toggle(&self) -> Result<()> {
        self.ask(ACT_INVOKE)
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        self.read(|_, node| if node.role == Role::Switch(true) { ToggleState_On } else { ToggleState_Off })
    }
}

impl IRawSelectionItem_Impl for Item_Impl {
    unsafe fn Select(&self) -> HRESULT {
        done(|| self.ask(ACT_INVOKE))
    }

    unsafe fn AddToSelection(&self) -> HRESULT {
        // One at a time, and one always is: there's nothing to add to. Asked of the one that's
        // chosen already, it's done. Asked of another, it would have to take the first one's
        // place, which is what `Select` is for.
        done(|| if self.read(|_, node| matches!(node.role, Role::Choice(true) | Role::Tab(true)))? { Ok(()) } else { Err(not_possible()) })
    }

    unsafe fn RemoveFromSelection(&self) -> HRESULT {
        // One of these is always chosen: choosing another is the way to stop choosing this.
        not_possible().code()
    }

    unsafe fn IsSelected(&self, out: *mut BOOL) -> HRESULT {
        unsafe { put(out, BOOL(0), || self.read(|_, node| matches!(node.role, Role::Choice(true) | Role::Tab(true)).into())) }
    }

    unsafe fn SelectionContainer(&self, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            give::<IRawSimple>(out, || {
                let holder = self.read(|tree, node| node.parent.filter(|p| tree.node(*p).is_some()))?;
                Ok(holder.map(|id| Item { of: self.of, id }.into()))
            })
        }
    }
}

/// For a set of choices or tabs: which one is chosen.
impl ISelectionProvider_Impl for Item_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let chosen = self.read(|tree, node| tree.chosen(node.id).flatten())?;
        unsafe {
            let array = vector(VT_UNKNOWN, usize::from(chosen.is_some()))?;
            if let Some(id) = chosen {
                // For this kind of vector the thing put in is the provider itself, and the
                // vector takes its own hold on it.
                SafeArrayPutElement(array, &0, item(self.of, id).as_raw())?;
            }
            Ok(array)
        }
    }

    fn CanSelectMultiple(&self) -> Result<BOOL> {
        Ok(false.into())
    }

    fn IsSelectionRequired(&self) -> Result<BOOL> {
        Ok(true.into())
    }
}

impl IValueProvider_Impl for Item_Impl {
    fn SetValue(&self, value: &PCWSTR) -> Result<()> {
        if !self.read(|_, node| node.role == Role::Edit)? {
            // Not a text box: there's nothing of it to set, switched on or not.
            return Err(not_possible());
        }
        if !self.read(|_, node| node.enabled)? {
            return Err(disabled());
        }
        let text = if value.is_null() { String::new() } else { unsafe { value.to_string() }.unwrap_or_default() };
        // The message carries the text's ticket rather than the text box's id: this text goes
        // with this message and no other.
        let ticket = leave_value(self.of.hwnd, self.id, text);
        if post(self.of.hwnd, ACT_SET_VALUE, ticket) {
            Ok(())
        } else {
            values().retain(|waiting| waiting.ticket != ticket);
            Err(gone())
        }
    }

    fn Value(&self) -> Result<BSTR> {
        self.read(|_, node| BSTR::from(node.value.as_deref().unwrap_or_default()))
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        self.read(|_, node| (node.role != Role::Edit || !node.enabled).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: i32, role: Role) -> Node {
        Node::new(id, role, format!("node {id}"), IRect::new(id * 10, 0, 10, 10))
    }

    /// A heading, a switch, a group of three choices, and a button.
    fn tree() -> Tree {
        Tree {
            name: "Settings".into(),
            help: String::new(),
            nodes: vec![
                node(1, Role::Heading),
                node(2, Role::Switch(false)),
                Node::new(3, Role::Group, "Colour", IRect::new(40, 0, 30, 10)),
                node(4, Role::Choice(true)).inside(3),
                node(5, Role::Choice(false)).inside(3),
                node(6, Role::Choice(false)).inside(3),
                node(7, Role::Button),
            ],
            keyboard: true,
            focus: None,
        }
    }

    #[test]
    fn stepping_goes_through_the_window_in_reading_order() {
        let t = tree();
        assert_eq!(t.go(None, Step::First), Some(Place::Node(1)));
        assert_eq!(t.go(None, Step::Last), Some(Place::Node(7)));
        assert_eq!(t.go(None, Step::Parent), None, "Windows knows the window's parent");
        assert_eq!(t.go(None, Step::Next), None);
        // Across the top: the group counts as one thing.
        let across: Vec<_> = std::iter::successors(Some(1), |id| match t.go(Some(*id), Step::Next) {
            Some(Place::Node(next)) => Some(next),
            _ => None,
        })
        .collect();
        assert_eq!(across, [1, 2, 3, 7]);
        assert_eq!(t.go(Some(7), Step::Previous), Some(Place::Node(3)));
        assert_eq!(t.go(Some(1), Step::Previous), None);
        assert_eq!(t.go(Some(1), Step::Parent), Some(Place::Window));
        assert_eq!(t.go(Some(1), Step::First), None);
    }

    #[test]
    fn a_group_holds_its_choices() {
        let t = tree();
        assert_eq!(t.go(Some(3), Step::First), Some(Place::Node(4)));
        assert_eq!(t.go(Some(3), Step::Last), Some(Place::Node(6)));
        assert_eq!(t.go(Some(4), Step::Next), Some(Place::Node(5)));
        assert_eq!(t.go(Some(6), Step::Next), None, "the button after the group isn't one of its choices");
        assert_eq!(t.go(Some(4), Step::Previous), None);
        assert_eq!(t.go(Some(5), Step::Parent), Some(Place::Node(3)));
        assert_eq!(t.go(Some(99), Step::Next), None, "a thing that has gone leads nowhere");
    }

    #[test]
    fn a_point_finds_the_thing_not_the_group_around_it() {
        let mut t = tree();
        assert_eq!(t.at(55, 5), Some(5));
        assert_eq!(t.at(25, 5), Some(2));
        assert_eq!(t.at(500, 500), None);
        // Between its choices, the group itself.
        t.nodes[4].rect = IRect::new(0, 100, 1, 1);
        assert_eq!(t.at(55, 5), Some(3));
        // Scrolled out of view, it isn't under anything.
        t.nodes[1].offscreen = true;
        assert_eq!(t.at(25, 5), None);
    }

    #[test]
    fn publishing_the_same_again_says_nothing() {
        assert_eq!(changes(&tree(), &tree()), []);
        // Moving, as when the page scrolls, isn't news either.
        let mut moved = tree();
        moved.nodes.iter_mut().for_each(|n| n.rect = n.rect.offset(0, -40));
        assert_eq!(changes(&tree(), &moved), []);
    }

    #[test]
    fn a_change_is_told_as_what_it_is() {
        let old = tree();
        let mut new = tree();
        new.nodes[1].role = Role::Switch(true);
        assert_eq!(changes(&old, &new), [Change::Toggled(2, true)]);

        let mut new = tree();
        new.nodes[3].role = Role::Choice(false);
        new.nodes[5].role = Role::Choice(true);
        assert_eq!(changes(&old, &new), [Change::Selected(6)], "the one chosen is announced, not the one given up");

        let mut new = tree();
        new.nodes[6].name = "Undo".into();
        new.nodes[6].value = Some("x".into());
        assert_eq!(changes(&old, &new), [Change::Named(7, "node 7".into(), "Undo".into()), Change::Valued(7, String::new(), "x".into())]);

        let mut new = tree();
        new.focus = Some(7);
        assert_eq!(changes(&old, &new), [Change::Focus(7)]);
        assert_eq!(changes(&new, &new.clone()), []);
        // Focus on something that isn't there is not announced.
        new.focus = Some(99);
        assert_eq!(changes(&old, &new), []);
    }

    #[test]
    fn things_coming_and_going_ask_for_a_fresh_look() {
        let old = tree();
        let mut new = tree();
        new.nodes.pop();
        assert_eq!(changes(&old, &new), [Change::Structure]);
        // The same id as a different kind of thing is a different thing.
        let mut new = tree();
        new.nodes[1].role = Role::Button;
        assert_eq!(changes(&old, &new), [Change::Structure]);
        // Focus still follows.
        new.focus = Some(2);
        assert_eq!(changes(&old, &new), [Change::Structure, Change::Focus(2)]);
    }

    #[test]
    fn the_focus_goes_only_where_the_keyboard_can_put_it() {
        let mut t = tree();
        let takes = |t: &Tree, id: i32| t.takes_focus(t.node(id).unwrap());
        assert!(takes(&t, 2) && takes(&t, 7), "a switch and a button");
        assert!(!takes(&t, 1) && !takes(&t, 3), "not text, nor what holds the choices");
        // Of a set of choices, the one chosen: that's where the arrow keys start from.
        assert!(takes(&t, 4) && !takes(&t, 5) && !takes(&t, 6));
        let tabs = Tree {
            nodes: vec![node(1, Role::Tabs), node(2, Role::Tab(false)).inside(1), node(3, Role::Tab(true)).inside(1), node(4, Role::Edit)],
            keyboard: true,
            ..Tree::default()
        };
        assert!(!takes(&tabs, 1) && !takes(&tabs, 2) && takes(&tabs, 3) && takes(&tabs, 4));
        // Not while it can't be used.
        t.nodes[6].enabled = false;
        assert!(!takes(&t, 7));
        // And nothing in a window the keyboard doesn't move around in.
        t.keyboard = false;
        assert!(t.nodes.iter().all(|n| !t.takes_focus(n)));
    }

    #[test]
    fn a_window_nobody_asked_about_is_not_listened_to() {
        let hwnd = HWND(0x7357 as *mut _);
        assert!(!listening(hwnd));
        // Publishing to it is kept, and costs no more than that.
        publish(hwnd, tree());
        assert!(!listening(hwnd));
        let window = now(hwnd).unwrap();
        assert_eq!(tree_of(window).map(|t| t.nodes.len()), Some(7));
        forget(hwnd);
        assert!(tree_of(window).is_none() && now(hwnd).is_none());
    }

    /// The window that has this handle now.
    fn now(hwnd: HWND) -> Option<Of> {
        WINDOWS.with(|w| w.borrow().get(&key(hwnd)).map(|w| Of { hwnd: key(hwnd), serial: w.serial }))
    }

    #[test]
    fn a_handle_used_again_is_a_different_window() {
        let hwnd = HWND(0x7359 as *mut _);
        publish(hwnd, tree());
        let first = now(hwnd).unwrap();
        forget(hwnd);
        // Windows gives the same handle to the next window.
        let mut other = tree();
        other.nodes.truncate(2);
        publish(hwnd, other);
        let second = now(hwnd).unwrap();
        assert_ne!(first, second);
        assert!(tree_of(first).is_none(), "what a client still holds from the first window finds nothing");
        assert_eq!(tree_of(second).map(|t| t.nodes.len()), Some(2));
        forget(hwnd);
    }

    #[test]
    fn a_set_of_choices_says_which_is_chosen() {
        let mut t = tree();
        assert_eq!(t.chosen(3), Some(Some(4)));
        t.nodes[3].role = Role::Choice(false);
        assert_eq!(t.chosen(3), Some(None), "still a set of choices with none chosen");
        assert_eq!(t.chosen(2), None, "a switch holds no choices");
        assert_eq!(t.chosen(99), None);
        let tabs = Tree { nodes: vec![node(1, Role::Tabs), node(2, Role::Tab(false)).inside(1), node(3, Role::Tab(true)).inside(1)], ..Tree::default() };
        assert_eq!(tabs.chosen(1), Some(Some(3)));
    }

    #[test]
    fn text_set_by_a_client_waits_for_its_window() {
        let hwnd = HWND(0x7358 as *mut _);
        let first = leave_value(key(hwnd), 4, "first".into());
        let second = leave_value(key(hwnd), 4, "second".into());
        let other = leave_value(key(hwnd), 5, "other".into());
        // Each message brings its own text, even two for the same box.
        assert_eq!(take_value(hwnd, second), Some((4, "second".into())));
        assert_eq!(take_value(hwnd, second), None, "and only once");
        assert_eq!(take_value(hwnd, first), Some((4, "first".into())));
        assert_eq!(take_value(HWND(0x7fff as *mut _), other), None, "not for another window");
        forget(hwnd);
        assert_eq!(take_value(hwnd, other), None, "a window that has gone takes its text with it");
    }

    #[test]
    fn text_nobody_comes_for_does_not_pile_up() {
        let hwnd = HWND(0x735b as *mut _);
        let tickets: Vec<i32> = (0..VALUES_KEPT * 3).map(|i| leave_value(key(hwnd), 4, i.to_string())).collect();
        assert!(values().iter().filter(|waiting| waiting.hwnd == key(hwnd)).count() <= VALUES_KEPT);
        assert_eq!(take_value(hwnd, tickets[0]), None, "the oldest gave way");
        assert!(take_value(hwnd, *tickets.last().unwrap()).is_some(), "the newest is still there");
        forget(hwnd);
    }

    /// Something no pointer could be, to show whether an answer was written over it.
    fn junk() -> *mut c_void {
        0xDEAD_usize as *mut c_void
    }

    /// Let go of an interface a provider gave.
    unsafe fn release(given: *mut c_void) {
        assert!(!given.is_null() && given != junk());
        drop(unsafe { IUnknown::from_raw(given) });
    }

    /// These call the providers as Windows does, through the interface, with something already
    /// in the place the answer goes.
    #[test]
    fn having_nothing_to_give_is_answered_with_a_null() {
        let hwnd = HWND(0x735a as *mut _);
        let mut shown = tree();
        shown.focus = None;
        publish(hwnd, shown);
        let of = now(hwnd).unwrap();
        unsafe {
            let window: IRawFragment = Root { of }.into();
            let last: IRawFragment = Item { of, id: 7 }.into();
            let heading: IRawSimple = Item { of, id: 1 }.into();
            let choice: IRawSelectionItem = Item { of, id: 4 }.into();

            // Nothing comes after the last thing in the window, and the window has no siblings
            // of its own to give.
            for (from, direction) in [(&last, NavigateDirection_NextSibling), (&last, NavigateDirection_FirstChild), (&window, NavigateDirection_Parent)] {
                let mut out = junk();
                assert_eq!(from.Navigate(direction, &mut out), S_OK);
                assert!(out.is_null());
            }
            // Something is given when there is something.
            let mut out = junk();
            assert_eq!(last.Navigate(NavigateDirection_PreviousSibling, &mut out), S_OK);
            release(out);
            let mut out = junk();
            assert_eq!(last.Navigate(NavigateDirection_Parent, &mut out), S_OK);
            release(out);

            // A heading can't be pressed, and nothing but the window has a host.
            let mut out = junk();
            assert_eq!(heading.GetPatternProvider(UIA_InvokePatternId, &mut out), S_OK);
            assert!(out.is_null());
            let mut out = junk();
            assert_eq!(heading.HostRawElementProvider(&mut out), S_OK);
            assert!(out.is_null());
            let mut out = junk();
            assert_eq!(choice.cast::<IRawSimple>().unwrap().GetPatternProvider(UIA_SelectionItemPatternId, &mut out), S_OK);
            release(out);
            // The choice is in a set; the set is the thing given.
            let mut out = junk();
            assert_eq!(choice.SelectionContainer(&mut out), S_OK);
            release(out);

            // Nothing has the focus.
            let root: IRawFragmentRoot = window.cast().unwrap();
            let mut out = junk();
            assert_eq!(root.GetFocus(&mut out), S_OK);
            assert!(out.is_null());
            // Neither the window nor its things have other windows inside them.
            let mut roots = junk() as *mut SAFEARRAY;
            assert_eq!(last.GetEmbeddedFragmentRoots(&mut roots), S_OK);
            assert!(roots.is_null());
            let mut id = junk() as *mut SAFEARRAY;
            assert_eq!(window.GetRuntimeId(&mut id), S_OK);
            assert!(id.is_null());

            // A caller that gives nowhere to put the answer is told so.
            assert_eq!(last.Navigate(NavigateDirection_Parent, std::ptr::null_mut()), E_POINTER);
            assert_eq!(heading.GetPropertyValue(UIA_NamePropertyId, std::ptr::null_mut()), E_POINTER);

            // Once the window has gone, everything fails, and still leaves nothing behind.
            forget(hwnd);
            let not_there = HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32);
            let mut out = junk();
            assert_eq!(last.Navigate(NavigateDirection_PreviousSibling, &mut out), not_there);
            assert!(out.is_null());
            let mut out = junk();
            assert_eq!(heading.GetPatternProvider(UIA_InvokePatternId, &mut out), not_there);
            assert!(out.is_null());
            let mut out = junk();
            assert_eq!(root.GetFocus(&mut out), not_there);
            assert!(out.is_null());
            let mut out = junk();
            assert_eq!(choice.SelectionContainer(&mut out), not_there);
            assert!(out.is_null());
            let mut name = std::mem::MaybeUninit::<VARIANT>::uninit();
            assert_eq!(heading.GetPropertyValue(UIA_NamePropertyId, name.as_mut_ptr()), not_there);
            assert!(name.assume_init().is_empty());
            let mut place = UiaRect { left: 1.0, top: 2.0, width: 3.0, height: 4.0 };
            assert_eq!(last.BoundingRectangle(&mut place), not_there);
            assert_eq!(place, UiaRect::default());
            let mut chosen = BOOL(7);
            assert_eq!(choice.IsSelected(&mut chosen), not_there);
            assert_eq!(chosen, BOOL(0));
            assert_eq!(last.SetFocus(), not_there);
        }
    }

    #[test]
    fn the_focus_is_not_put_where_it_cannot_go() {
        let hwnd = HWND(0x735c as *mut _);
        publish(hwnd, tree());
        let of = now(hwnd).unwrap();
        let refused = HRESULT(UIA_E_INVALIDOPERATION as i32);
        unsafe {
            for id in [1, 3, 5] {
                let thing: IRawFragment = Item { of, id }.into();
                assert_eq!(thing.SetFocus(), refused, "node {id}");
            }
        }
        forget(hwnd);
    }

    #[test]
    fn text_is_not_set_on_what_is_not_a_text_box() {
        let hwnd = HWND(0x735d as *mut _);
        publish(hwnd, tree());
        let of = now(hwnd).unwrap();
        // A switch and a button: there, switched on, and with no text to set.
        for id in [2, 7] {
            let thing: IValueProvider = Item { of, id }.into();
            let refused = unsafe { thing.SetValue(windows::core::w!("text")) }.unwrap_err();
            assert_eq!(refused.code(), HRESULT(UIA_E_INVALIDOPERATION as i32), "node {id}");
        }
        assert!(values().iter().all(|waiting| waiting.hwnd != hwnd.0 as isize), "and nothing is left waiting for it");
        forget(hwnd);
    }

    #[test]
    fn a_choice_is_not_added_to_the_one_already_made() {
        let hwnd = HWND(0x735e as *mut _);
        publish(hwnd, tree());
        let of = now(hwnd).unwrap();
        let refused = HRESULT(UIA_E_INVALIDOPERATION as i32);
        unsafe {
            // The one that's chosen: adding it changes nothing, and that's fine.
            let chosen: IRawSelectionItem = Item { of, id: 4 }.into();
            assert_eq!(chosen.AddToSelection(), S_OK);
            // Another: one at a time, so it isn't added, and it doesn't quietly take over.
            let other: IRawSelectionItem = Item { of, id: 5 }.into();
            assert_eq!(other.AddToSelection(), refused);
            // And the chosen one can't be let go of: one always is.
            assert_eq!(chosen.RemoveFromSelection(), refused);
        }
        forget(hwnd);
    }

    /// The providers read what belongs to the thread that made them. They mustn't claim they
    /// can be called from any thread, or COM would let a client do exactly that.
    #[test]
    fn providers_stay_on_the_thread_that_made_them() {
        use windows::Win32::System::Com::IAgileObject;
        // `IMarshal`, by which an object says how it's to be carried between threads.
        let marshal = windows::core::GUID::from_u128(0x00000003_0000_0000_c000_000000000046);
        let of = Of { hwnd: 0x735d, serial: 0 };
        for provider in [IUnknown::from(Root { of }), IUnknown::from(Item { of, id: 1 })] {
            assert!(provider.cast::<IAgileObject>().is_err());
            let mut out = std::ptr::null_mut();
            assert!(unsafe { provider.query(&marshal, &mut out) }.is_err() && out.is_null());
            assert!(provider.cast::<IRawElementProviderSimple>().is_ok(), "known to Windows by its own name for the interface");
        }
    }
}
