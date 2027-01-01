//! Asking the desktop's portals for things. A portal answers a request later, with a signal on
//! an object of the request's own, so each ask is a call and then a wait.

use super::dbus;
use gio::prelude::*;
use glib::Variant;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

pub const DESKTOP: &str = "org.freedesktop.portal.Desktop";
pub const OBJECT: &str = "/org/freedesktop/portal/desktop";

/// How an ask ended when it didn't work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The user said no, or closed the dialog.
    Declined,
    /// The portal isn't there, or couldn't do it.
    Failed(String),
    /// No answer in the time given.
    TimedOut,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Declined => write!(f, "it wasn't allowed"),
            Failure::Failed(why) => write!(f, "{why}"),
            Failure::TimedOut => write!(f, "the desktop didn't answer"),
        }
    }
}

static TOKENS: AtomicU32 = AtomicU32::new(1);

/// A name of this process's own for a request or a session.
pub fn token() -> String {
    format!("prism_{}_{}", std::process::id(), TOKENS.fetch_add(1, Ordering::Relaxed))
}

/// This connection's name as it appears in the paths of its requests.
fn sender(bus: &gio::DBusConnection) -> String {
    bus.unique_name().map(|name| name.trim_start_matches(':').replace('.', "_")).unwrap_or_default()
}

/// The version of a portal's interface, or `None` if this desktop doesn't have it.
pub fn version(bus: &gio::DBusConnection, iface: &str) -> Option<u32> {
    dbus::property(bus, DESKTOP, OBJECT, iface, "version")?.get::<u32>()
}

/// Listening for a request's answer, and for the portal going away before it gives one.
type Listening = Rc<RefCell<Option<[gio::SignalSubscription; 2]>>>;

/// A request that's been made and not answered yet. Dropped, the answer is still waited for
/// and handed on: only [`Pending::cancel`] gives it up.
pub struct Pending {
    listening: Listening,
    bus: gio::DBusConnection,
    path: String,
}

impl Pending {
    /// Tell the portal the answer's no longer wanted, which takes its dialog down.
    pub fn cancel(self) {
        self.listening.borrow_mut().take();
        self.bus.call(Some(DESKTOP), &self.path, "org.freedesktop.portal.Request", "Close", None, None, gio::DBusCallFlags::NONE, 1000, gio::Cancellable::NONE, |_| {});
    }
}

/// What's called with a request's answer.
type Done = Box<dyn FnOnce(Result<glib::VariantDict, Failure>)>;

/// Make a request, and hand its answer to `done` on this thread's main loop when it comes.
/// `args` is given the request's token and builds the method's arguments around it.
pub fn request(bus: &gio::DBusConnection, iface: &str, method: &str, args: impl FnOnce(&str) -> Variant, done: impl FnOnce(Result<glib::VariantDict, Failure>) + 'static) -> Pending {
    let token = token();
    let path = format!("{OBJECT}/request/{}/{token}", sender(bus));
    let done: Rc<RefCell<Option<Done>>> = Rc::new(RefCell::new(Some(Box::new(done))));
    let listening: Listening = Rc::new(RefCell::new(None));
    let answered = {
        let (done, listening) = (done.clone(), listening.clone());
        move |signal: gio::DBusSignalRef| {
            let Some(done) = done.borrow_mut().take() else { return };
            // Let go of the subscription once this call has returned: it's what's calling.
            // On this thread's own loop, which on a worker isn't the default one.
            let held = listening.borrow_mut().take();
            glib::MainContext::ref_thread_default().spawn_local(async move { drop(held) });
            let code = signal.parameters.child_value(0).get::<u32>().unwrap_or(2);
            done(match code {
                0 => Ok(glib::VariantDict::new(Some(&signal.parameters.child_value(1)))),
                1 => Err(Failure::Declined),
                _ => Err(Failure::Failed("the desktop couldn't do it".into())),
            });
        }
    };
    // A portal that crashes or is restarted never answers what it was asked before.
    let gone = {
        let (done, listening) = (done.clone(), listening.clone());
        move |signal: gio::DBusSignalRef| {
            // The name, who had it, and who has it now.
            let owner = |at: usize| signal.parameters.child_value(at).get::<String>().unwrap_or_default();
            if owner(1).is_empty() {
                return;
            }
            let Some(done) = done.borrow_mut().take() else { return };
            let held = listening.borrow_mut().take();
            glib::MainContext::ref_thread_default().spawn_local(async move { drop(held) });
            done(Err(Failure::Failed("the desktop's portal stopped before it answered".into())));
        }
    };
    // Listening starts before the call, so an answer that comes at once isn't missed.
    *listening.borrow_mut() = Some([
        bus.subscribe_to_signal(Some(DESKTOP), Some("org.freedesktop.portal.Request"), Some("Response"), Some(&path), None, gio::DBusSignalFlags::NONE, answered),
        bus.subscribe_to_signal(Some("org.freedesktop.DBus"), Some("org.freedesktop.DBus"), Some("NameOwnerChanged"), Some("/org/freedesktop/DBus"), Some(DESKTOP), gio::DBusSignalFlags::NONE, gone),
    ]);
    let args = args(&token);
    let failed = {
        let (done, listening) = (done.clone(), listening.clone());
        move |why: String| {
            listening.borrow_mut().take();
            if let Some(done) = done.borrow_mut().take() {
                done(Err(Failure::Failed(why)));
            }
        }
    };
    bus.call(Some(DESKTOP), OBJECT, iface, method, Some(&args), None, gio::DBusCallFlags::NONE, 10_000, gio::Cancellable::NONE, move |reply| {
        if let Err(e) = reply {
            failed(e.message().to_string());
        }
    });
    Pending { listening, bus: bus.clone(), path }
}

/// Make a request and wait here for its answer, for up to `wait`. For worker threads: the wait
/// runs a main loop of this call's own, and the thread's other work stands still meanwhile.
pub fn request_and_wait(iface: &str, method: &str, args: impl FnOnce(&str) -> Variant, wait: Duration) -> Result<glib::VariantDict, Failure> {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).map_err(|e| Failure::Failed(e.message().to_string()))?;
            let main_loop = glib::MainLoop::new(Some(&context), false);
            let answer: Rc<RefCell<Option<Result<glib::VariantDict, Failure>>>> = Rc::new(RefCell::new(None));
            let pending = request(&bus, iface, method, args, {
                let (answer, main_loop) = (answer.clone(), main_loop.clone());
                move |result| {
                    *answer.borrow_mut() = Some(result);
                    main_loop.quit();
                }
            });
            let timer = glib::timeout_source_new(wait, None, glib::Priority::DEFAULT, {
                let main_loop = main_loop.clone();
                move || {
                    main_loop.quit();
                    glib::ControlFlow::Break
                }
            });
            timer.attach(Some(&context));
            if answer.borrow().is_none() {
                main_loop.run();
            }
            timer.destroy();
            let result = answer.borrow_mut().take();
            match result {
                Some(result) => {
                    drop(pending);
                    result
                }
                None => {
                    pending.cancel();
                    Err(Failure::TimedOut)
                }
            }
        })
        .unwrap_or_else(|_| Err(Failure::Failed("couldn't wait for the desktop".into())))
}

/// Ask where to save a file, with the desktop's own file chooser. `parent` names the window
/// it belongs to ("wayland:…" or "x11:…"), or is empty. `done` gets the file, or `None` if the
/// user closed the chooser or there's no chooser to show. `None` if it couldn't be asked.
pub fn save_file(parent: &str, title: &str, folder: &std::path::Path, name: &str, done: impl FnOnce(Option<std::path::PathBuf>) + 'static) -> Option<Pending> {
    use std::os::unix::ffi::OsStrExt;
    let bus = super::dbus::session()?;
    version(&bus, "org.freedesktop.portal.FileChooser")?;
    // A path goes to the portal as bytes with a zero at the end.
    let mut folder_bytes = folder.as_os_str().as_bytes().to_vec();
    folder_bytes.push(0);
    let filters = Variant::parse(Some(glib::VariantTy::new("a(sa(us))").expect("a valid type")), "[('PNG image', [(0, '*.png')])]").expect("a valid filter list");
    let (parent, title, name) = (parent.to_string(), title.to_string(), name.to_string());
    let args = move |token: &str| {
        let options = super::dbus::dict(&[
            ("handle_token", token.to_variant()),
            ("modal", true.to_variant()),
            ("current_name", name.to_variant()),
            ("current_folder", Variant::array_from_fixed_array(&folder_bytes)),
            ("filters", filters),
        ]);
        Variant::tuple_from_iter([parent.to_variant(), title.to_variant(), options])
    };
    Some(request(&bus, "org.freedesktop.portal.FileChooser", "SaveFile", args, move |answer| {
        let chosen = answer.ok().and_then(|results| results.lookup::<Vec<String>>("uris").ok().flatten()).and_then(|uris| uris.into_iter().next()).and_then(|uri| gio::File::for_uri(&uri).path());
        // A name typed without an ending is still a PNG.
        done(chosen.map(|path| if path.extension().is_none() { path.with_extension("png") } else { path }));
    }))
}
