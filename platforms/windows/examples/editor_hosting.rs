//! A trial, not part of View: the two ways of putting Windows' RichEdit editor in View's window,
//! drawn with View's own device, fonts and colours so they can be set beside its text page.
//!
//! `editor_hosting <window|switched|drawn> <file> [light] [select=FROM,TO] [bits=HEX] [bar]`
//!
//! `window` puts a RichEdit window over the page. `switched` does too, and asks it to draw
//! through Direct2D. `drawn` has no window: the editor draws into View's own picture.
//! What it finds out goes to `%TEMP%\editor-hosting.txt`.

#![cfg_attr(windows, windows_subsystem = "windows")]
#![allow(dead_code)]

#[cfg(windows)]
#[path = "../src/gfx.rs"]
mod gfx;
#[cfg(windows)]
#[path = "../src/text.rs"]
mod text;
#[cfg(windows)]
#[path = "../src/theme.rs"]
mod theme;
#[cfg(windows)]
#[path = "../src/util.rs"]
mod util;

#[cfg(windows)]
#[path = "editor_hosting/host.rs"]
mod host;
#[cfg(windows)]
#[path = "editor_hosting/trial.rs"]
mod trial;

fn main() {
    #[cfg(windows)]
    trial::run();
}
