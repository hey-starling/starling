//! The desktop app, menu bar icon, message island and local browser window.

pub(crate) mod gui;
#[cfg(target_os = "macos")]
pub(crate) mod island;
pub(crate) mod peerly;
pub(crate) mod tray;

pub(crate) mod navigation;

pub(crate) mod message_link;
