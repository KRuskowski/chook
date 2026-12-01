//! chook-gui: the desktop app for chook.
//!
//! The app is its own process. It starts `chook serve --stdio` in the
//! project folder and speaks JSON-RPC 2.0 to it, one message per line
//! (docs/protocol.md); the engine locks itself into the folder, and this
//! process, which needs the GPU and the display and cannot be locked,
//! has no file tools at all.
//!
//! - [`model`]: the state machine, protocol lines in, state and requests
//!   out; no window, no process.
//! - [`transcript`]: a conversation as cards, built from events.
//! - [`app`]: widget trees, input routing and actions on top of the
//!   model, still without a window.
//! - [`view`], [`ui`], [`highlight`]: the gloomy widgets.
//! - [`editing`]: what the editor works out from a text (search,
//!   lines, brackets).
//! - [`about`]: the app's version and build, chook's, and the links of
//!   Settings › About.
//! - [`motion`]: the chick, the shimmer and the animations' timings.
//! - [`sizes`]: the window's zoom and the sizes of code and text.
//! - [`rpc`]: the child process and its reader threads.
//! - [`hub`]: one child process per session (tab), between them and
//!   the app.
//! - [`start`]: the command line, finding chook, recent folders.
//! - [`projects`]: how a session's chook starts, saved projects of
//!   several folders, path completion.

pub mod about;
pub mod app;
pub mod attach;
pub mod editing;
pub mod elide;
pub mod glue;
pub mod highlight;
pub mod hub;
pub mod memgraph;
pub mod model;
pub mod motion;
pub mod picker;
pub mod projects;
pub mod rpc;
pub mod sizes;
pub mod start;
pub mod transcript;
pub mod ui;
pub mod update;
pub mod view;

/// The chicken icon (packaging/icons), for the window.
pub const ICON_PNG: &[u8] =
  include_bytes!("../../packaging/icons/png/chook-64.png");

/// The icon as RGBA pixels with its size.
pub fn icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
  let img =
    image::load_from_memory_with_format(ICON_PNG, image::ImageFormat::Png)
      .ok()?
      .to_rgba8();
  let (w, h) = img.dimensions();
  Some((img.into_raw(), w, h))
}

#[cfg(test)]
mod tests {
  #[test]
  fn the_icon_decodes() {
    let (rgba, w, h) = super::icon_rgba().expect("a PNG");
    assert_eq!((w, h), (64, 64));
    assert_eq!(rgba.len(), 64 * 64 * 4);
  }
}
