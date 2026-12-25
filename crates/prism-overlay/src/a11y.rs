//! What a window tells a screen reader, as a plain description that no system is needed for.
//!
//! Prism draws its own controls, so the system has nothing to describe them with unless Prism
//! says what's there. Each window publishes a small tree of what it's showing: a name, a role
//! and a place on the screen for every control. The host serves that tree through whatever its
//! system's screen readers read.

use prism_core::IRect;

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
    pub fn same_kind(self, other: Role) -> bool {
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
pub enum Step {
    Parent,
    Next,
    Previous,
    First,
    Last,
}

/// Where a step lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Window,
    Node(i32),
}

impl Tree {
    pub fn node(&self, id: i32) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn children(&self, parent: Option<i32>) -> impl DoubleEndedIterator<Item = &Node> {
        self.nodes.iter().filter(move |n| n.parent == parent)
    }

    /// Where `step` leads from the node `from`, or from the window itself for `None`. `None`
    /// when there's nothing that way. The window's own parent and siblings are the system's to say.
    pub fn go(&self, from: Option<i32>, step: Step) -> Option<Place> {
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
    pub fn chosen(&self, holder: i32) -> Option<Option<i32>> {
        let mut choices = self.children(Some(holder)).filter(|n| matches!(n.role, Role::Choice(_) | Role::Tab(_))).peekable();
        choices.peek()?;
        Some(choices.find(|n| matches!(n.role, Role::Choice(true) | Role::Tab(true))).map(|n| n.id))
    }

    /// Whether the keyboard focus can be on `node`: what a client is told, and what it's held
    /// to when it asks for the focus to be put there.
    pub fn takes_focus(&self, node: &Node) -> bool {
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
    pub fn at(&self, x: i32, y: i32) -> Option<i32> {
        let under = |n: &&Node| !n.offscreen && n.rect.contains(x, y);
        let holder = |n: &&Node| matches!(n.role, Role::Group | Role::Tabs);
        self.nodes.iter().rev().filter(under).find(|n| !holder(n)).or_else(|| self.nodes.iter().rev().filter(under).find(holder)).map(|n| n.id)
    }
}

/// What a client should be told when a window goes from showing one tree to another.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Things came, went or moved: look at the window again.
    Structure,
    Focus(i32),
    Toggled(i32, bool),
    Selected(i32),
    Named(i32, String, String),
    Valued(i32, String, String),
}

pub fn changes(old: &Tree, new: &Tree) -> Vec<Change> {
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
