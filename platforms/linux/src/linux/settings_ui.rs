//! Settings and the welcome.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    General,
    Welcome,
}

pub fn open(_page: Page) {}

pub fn close() {}

pub fn run(_page: Page) -> i32 {
    0
}
