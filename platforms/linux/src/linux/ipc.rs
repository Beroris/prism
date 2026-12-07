//! One instance. The first Prism listens on a socket in the user's runtime folder; starting it
//! again hands the command over that socket and exits. Settings, which runs as a process of
//! its own, asks the resident Prism things the same way.
//!
//! A conversation is one line each way: the command, then the answer.

use super::util::runtime_dir;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

fn socket_path() -> PathBuf {
    runtime_dir().join("prism.sock")
}

pub enum Claim {
    /// This is the first: it listens. The lock is held for as long as the file is.
    First(UnixListener, std::fs::File),
    /// Another Prism is running, and this is the line to it.
    Running(UnixStream),
    /// Neither worked: the runtime folder can't be written, or the like.
    Failed(String),
}

/// Find out whether this is the first Prism, and become it if so. Who's first is decided by a
/// lock on a file, which the kernel lets go of however Prism ends, so a socket left behind by a
/// crash is never taken for a running Prism.
pub fn claim() -> Claim {
    let lock_path = runtime_dir().join("prism.lock");
    let lock = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path) {
        Ok(file) => file,
        Err(e) => return Claim::Failed(format!("can't open {}: {e}", lock_path.display())),
    };
    // Another start may be a moment ahead and not listening yet: try a few times.
    for attempt in 0..40 {
        if rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_ok() {
            let path = socket_path();
            let _ = std::fs::remove_file(&path);
            return match UnixListener::bind(&path) {
                Ok(listener) => Claim::First(listener, lock),
                Err(e) => Claim::Failed(format!("can't listen on {}: {e}", path.display())),
            };
        }
        if let Ok(stream) = UnixStream::connect(socket_path()) {
            return Claim::Running(stream);
        }
        std::thread::sleep(Duration::from_millis(5 + attempt * 5));
    }
    Claim::Failed("another Prism holds the lock but isn't answering".into())
}

/// Say `line` on an open connection and wait for the answer.
pub fn ask_on(mut stream: UnixStream, line: &str, wait: Duration) -> Option<String> {
    let _ = stream.set_read_timeout(Some(wait));
    stream.write_all(format!("{line}\n").as_bytes()).ok()?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).ok()?;
    Some(answer.trim_end().to_string())
}

/// Ask the running Prism something. `None` if there isn't one, or it didn't answer in time.
pub fn ask(line: &str, wait: Duration) -> Option<String> {
    ask_on(UnixStream::connect(socket_path()).ok()?, line, wait)
}

/// The other end of a conversation: answers it, once.
pub struct Reply(UnixStream);

impl Reply {
    pub fn send(mut self, answer: &str) {
        let _ = self.0.write_all(format!("{answer}\n").as_bytes());
    }
}

/// Listen on a thread of its own, which sleeps in `accept` until someone connects. Each line
/// that comes in is handed to `handle`, on that thread: it passes it on to the main loop.
pub fn serve(listener: UnixListener, handle: impl Fn(String, Reply) + Send + 'static) {
    let started = std::thread::Builder::new().name("prism-ipc".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            // Someone who connects and says nothing mustn't hold the door shut for the rest.
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            let Ok(reader) = stream.try_clone() else { continue };
            if BufReader::new(reader).read_line(&mut line).is_ok() && !line.trim().is_empty() {
                handle(line.trim().to_string(), Reply(stream));
            }
        }
    });
    if let Err(e) = started {
        super::util::log(&format!("couldn't start listening for commands: {e}"));
    }
}

/// On the way out: take the socket away, so the next start doesn't find one nobody answers.
pub fn close() {
    let _ = std::fs::remove_file(socket_path());
}
