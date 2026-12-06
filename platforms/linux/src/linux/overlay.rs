//! The capture overlay's window.

use super::app::Ended;
use prism_overlay::Options;

pub fn is_open() -> bool {
    false
}

pub fn live_unavailable() -> Option<&'static str> {
    Some("not yet")
}

pub fn open(_opts: Options, _token: Option<String>, ended: impl FnOnce(Ended) + Send + 'static) {
    ended(Ended::CouldNotCapture);
}

pub fn close() {}
