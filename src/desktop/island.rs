//! The macOS message island. Its snapshot comes from the daemon; viewing never consumes a pending item.
//!
//! What a card says and can do (`card`), and when its message was (`time`); when the island opens, stays up and
//! closes by itself (`presentation`); which display it sits on and its shape there (`geometry`), and how that shape
//! moves (`motion`); why an action didn't happen, for a moment (`tip`). `mac` draws all of it in an AppKit panel and
//! turns clicks into `Interaction`s for the tray.
mod card;
mod geometry;
#[cfg(target_os = "macos")]
mod mac;
mod motion;
mod presentation;
mod time;
mod tip;

pub use card::Interaction;
#[cfg(target_os = "macos")]
pub use mac::{Island, Revealed};
