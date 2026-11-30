//! Screenshots, only ever when the user asks for one (`/screenshot`, the
//! desktop app's button): the model has no tool that takes them.
//!
//! The locked session cannot reach the display, so its supervisor takes
//! the screenshot ([`crate::supervisor`], request `screenshot`), and the
//! desktop app runs `chook __screenshot`, which does the same in a process
//! of its own. Both end up in [`screenshot`]:
//!
//! - **Linux**: the desktop portal's Screenshot interface
//!   (`org.freedesktop.portal.Screenshot` on the session bus), which asks
//!   the user itself and, with `area`, lets them pick a window or region.
//!   Without a portal: `grim` (with `slurp` for an area) on Wayland,
//!   `maim` (`-s` for an area) on X11, when installed.
//! - **Windows**: the system's snipping overlay (`ms-screenclip:`), which
//!   puts the snip on the clipboard; chook waits for the clipboard to
//!   change and takes the image from it. Only on the desktop the user
//!   sees: from a remote shell or a service the overlay would open where
//!   nobody can answer it.
//! - **macOS**: `screencapture -i` (area) or `screencapture`.
//!
//! When none of these is there, the error says so.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// How long the user has to take the screenshot.
pub const WAIT: Duration = Duration::from_secs(180);

/// What came of asking for a screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shot {
  /// The image, as PNG (or as the file the portal wrote).
  Image(Vec<u8>),
  /// The user cancelled.
  Cancelled,
}

/// The hidden argument of `chook __screenshot [--area]`: the PNG on
/// stdout, exit code 3 when the user cancelled.
pub const ARG: &str = "__screenshot";

/// Takes a screenshot the way the platform offers; `area` lets the user
/// pick a part of the screen where the platform can.
pub fn screenshot(area: bool) -> Result<Shot> {
  platform(area)
}

#[cfg(target_os = "linux")]
fn platform(area: bool) -> Result<Shot> {
  let mut tried = Vec::new();
  match portal_screenshot(None, area, WAIT) {
    Ok(shot) => return Ok(shot),
    Err(e) => tried.push(format!("desktop portal: {e:#}")),
  }
  let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
  if wayland && on_path("grim") {
    return grim(area && on_path("slurp"));
  }
  if std::env::var_os("DISPLAY").is_some() && on_path("maim") {
    let mut cmd = std::process::Command::new("maim");
    if area {
      cmd.arg("-s");
    }
    return from_program(cmd, "maim");
  }
  tried.push(if wayland {
    "grim is not installed".to_string()
  } else {
    "maim is not installed".to_string()
  });
  anyhow::bail!(
    "no way to take a screenshot here ({}); install xdg-desktop-portal \
     with a backend for your desktop, or grim and slurp (Wayland), or maim \
     (X11)",
    tried.join("; ")
  )
}

#[cfg(target_os = "macos")]
fn platform(area: bool) -> Result<Shot> {
  // A private file of chook's own; screencapture writes over it.
  let file = crate::scratch::file("screenshot", "png")
    .context("cannot create a temporary file for the screenshot")?;
  let mut cmd = std::process::Command::new("screencapture");
  if area {
    cmd.arg("-i");
  }
  cmd.arg(file.path());
  let status = cmd.status().context("cannot start screencapture")?;
  let bytes = std::fs::read(file.path());
  drop(file);
  match bytes {
    Ok(b) if status.success() && !b.is_empty() => Ok(Shot::Image(b)),
    _ => Ok(Shot::Cancelled),
  }
}

#[cfg(windows)]
fn platform(_area: bool) -> Result<Shot> {
  if !has_desktop() {
    anyhow::bail!(
      "no way to take a screenshot here: this session has no desktop the \
       user sees (a remote shell or a service)"
    );
  }
  windows::snip(WAIT)
}

/// Whether this process runs on the desktop the user sees, where a
/// screenshot can be taken: on Windows its window station is the visible
/// one (not under ssh or as a service); elsewhere always true (Linux and
/// macOS find out by trying).
pub fn has_desktop() -> bool {
  #[cfg(windows)]
  {
    windows::visible_window_station()
  }
  #[cfg(not(windows))]
  {
    true
  }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn platform(_area: bool) -> Result<Shot> {
  anyhow::bail!("chook cannot take screenshots on this system")
}

/// Whether `program` is on `PATH`.
#[cfg(unix)]
pub fn on_path(program: &str) -> bool {
  use std::os::unix::fs::PermissionsExt;
  std::env::var_os("PATH").is_some_and(|path| {
    std::env::split_paths(&path).any(|dir| {
      std::fs::metadata(dir.join(program))
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
  })
}

/// `grim -` (the whole screen), or with `area` `slurp` first for the
/// region.
#[cfg(target_os = "linux")]
fn grim(area: bool) -> Result<Shot> {
  let mut cmd = std::process::Command::new("grim");
  if area {
    let out = std::process::Command::new("slurp")
      .output()
      .context("cannot start slurp")?;
    if !out.status.success() {
      return Ok(Shot::Cancelled);
    }
    let geometry = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !valid_geometry(&geometry) {
      anyhow::bail!("slurp gave no region");
    }
    cmd.arg("-g").arg(geometry);
  }
  cmd.arg("-");
  from_program(cmd, "grim")
}

/// `x,y wxh`, as slurp prints it.
pub fn valid_geometry(g: &str) -> bool {
  let Some((pos, size)) = g.split_once(' ') else {
    return false;
  };
  let (Some((x, y)), Some((w, h))) =
    (pos.split_once(','), size.split_once('x'))
  else {
    return false;
  };
  let edge = |s: &str| s.parse::<u32>().is_ok_and(|n| n > 0);
  x.parse::<i64>().is_ok() && y.parse::<i64>().is_ok() && edge(w) && edge(h)
}

/// Runs a screenshot program that writes the PNG to stdout.
#[cfg(unix)]
fn from_program(mut cmd: std::process::Command, name: &str) -> Result<Shot> {
  let out = cmd
    .stdin(std::process::Stdio::null())
    .stderr(std::process::Stdio::piped())
    .output()
    .with_context(|| format!("cannot start {name}"))?;
  if !out.status.success() || out.stdout.is_empty() {
    return Ok(Shot::Cancelled);
  }
  Ok(Shot::Image(out.stdout))
}

/// The file a `file://` URI names, with `%XX` escapes decoded.
pub fn file_of_uri(uri: &str) -> Option<std::path::PathBuf> {
  let rest = uri.strip_prefix("file://")?;
  // A host part (`file://localhost/...`) is allowed, others are not.
  let path = match rest.find('/') {
    Some(0) => rest,
    Some(i) if &rest[..i] == "localhost" => &rest[i..],
    _ => return None,
  };
  let bytes = path.as_bytes();
  let mut out = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    if bytes[i] == b'%' {
      if i + 2 >= bytes.len() {
        return None;
      }
      let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
      out.push(u8::from_str_radix(hex, 16).ok()?);
      i += 3;
      continue;
    } else {
      out.push(bytes[i]);
      i += 1;
    }
  }
  #[cfg(unix)]
  {
    use std::os::unix::ffi::OsStringExt;
    Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(out)))
  }
  #[cfg(not(unix))]
  {
    Some(std::path::PathBuf::from(String::from_utf8(out).ok()?))
  }
}

/// The portal's Screenshot request on the session bus (`bus`: another
/// bus address, for tests). The portal asks the user; with `area` it
/// lets them choose what to take. Waits up to `wait` for the answer.
#[cfg(target_os = "linux")]
pub fn portal_screenshot(
  bus: Option<&str>,
  area: bool,
  wait: Duration,
) -> Result<Shot> {
  use std::collections::HashMap;
  use std::sync::{Arc, Mutex};

  use dbus::arg::{PropMap, RefArg, Variant};
  use dbus::blocking::Connection;
  use dbus::message::MatchRule;

  const DEST: &str = "org.freedesktop.portal.Desktop";
  const PATH: &str = "/org/freedesktop/portal/desktop";

  let conn = match bus {
    Some(address) => Connection::new_address(address),
    None => Connection::new_session(),
  }
  .context("no session bus")?;
  let token = format!(
    "chook_{}_{}",
    std::process::id(),
    std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map(|d| d.subsec_nanos())
      .unwrap_or(0)
  );
  // The portal answers on a request object whose path it derives from
  // our name and the token; listening before asking avoids a race.
  let sender = conn
    .unique_name()
    .to_string()
    .trim_start_matches(':')
    .replace('.', "_");
  let handle = format!("{PATH}/request/{sender}/{token}");
  type Answer = Option<(u32, Option<String>)>;
  let answer: Arc<Mutex<Answer>> = Arc::new(Mutex::new(None));
  let listen = |path: String| -> Result<()> {
    let slot = Arc::clone(&answer);
    let rule =
      MatchRule::new_signal("org.freedesktop.portal.Request", "Response")
        .with_path(path);
    conn
      .add_match(rule, move |(code, results): (u32, PropMap), _, _| {
        let uri = results
          .get("uri")
          .and_then(|v| v.0.as_str())
          .map(str::to_string);
        *slot.lock().unwrap() = Some((code, uri));
        false
      })
      .context("cannot listen for the portal's answer")?;
    Ok(())
  };
  listen(handle.clone())?;
  let proxy = conn.with_proxy(DEST, PATH, Duration::from_secs(25));
  let mut options: PropMap = HashMap::new();
  options.insert(
    "handle_token".into(),
    Variant(Box::new(token) as Box<dyn RefArg>),
  );
  options.insert(
    "interactive".into(),
    Variant(Box::new(area) as Box<dyn RefArg>),
  );
  let (path,): (dbus::Path,) = proxy
    .method_call(
      "org.freedesktop.portal.Screenshot",
      "Screenshot",
      ("", options),
    )
    .map_err(|e| {
      anyhow::anyhow!("{}", e.message().unwrap_or("the portal refused"))
    })?;
  // Older portals pick the path themselves.
  if path.to_string() != handle {
    listen(path.to_string())?;
  }
  let deadline = Instant::now() + wait;
  loop {
    if let Some((code, uri)) = answer.lock().unwrap().take() {
      return match (code, uri) {
        (0, Some(uri)) => {
          let file = file_of_uri(&uri)
            .with_context(|| format!("the portal answered {uri}"))?;
          let bytes = std::fs::read(&file).with_context(|| {
            format!("cannot read the screenshot {}", file.display())
          })?;
          Ok(Shot::Image(bytes))
        }
        (0, None) => anyhow::bail!("the portal answered without an image"),
        (1, _) => Ok(Shot::Cancelled),
        _ => anyhow::bail!("the portal could not take the screenshot"),
      };
    }
    if Instant::now() >= deadline {
      anyhow::bail!("no screenshot within {} s", wait.as_secs());
    }
    conn
      .process(Duration::from_millis(200))
      .context("lost the session bus")?;
  }
}

#[cfg(windows)]
mod windows {
  use super::*;

  #[link(name = "user32")]
  unsafe extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
  }

  /// Whether this process's window station is the interactive one.
  pub fn visible_window_station() -> bool {
    use windows_sys::Win32::System::StationsAndDesktops::{
      GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS,
      USEROBJECTFLAGS,
    };
    // USEROBJECTFLAGS.dwFlags of the interactive window station (winuser.h;
    // windows-sys has it under UI_WindowsAndMessaging).
    const WSF_VISIBLE: u32 = 1;
    let mut flags = USEROBJECTFLAGS {
      fInherit: 0,
      fReserved: 0,
      dwFlags: 0,
    };
    let mut needed = 0u32;
    // SAFETY: the pseudo handle needs no closing; `flags` is as large as
    // the length passed.
    let ok = unsafe {
      GetUserObjectInformationW(
        GetProcessWindowStation(),
        UOI_FLAGS,
        (&raw mut flags).cast(),
        std::mem::size_of::<USEROBJECTFLAGS>() as u32,
        &mut needed,
      )
    };
    ok != 0 && flags.dwFlags & WSF_VISIBLE != 0
  }

  /// The snipping overlay; the snip comes back on the clipboard.
  pub fn snip(wait: Duration) -> Result<Shot> {
    let before = unsafe { GetClipboardSequenceNumber() };
    std::process::Command::new("explorer.exe")
      .arg("ms-screenclip:")
      .spawn()
      .context("cannot open the snipping overlay (ms-screenclip:)")?;
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
      std::thread::sleep(Duration::from_millis(250));
      if unsafe { GetClipboardSequenceNumber() } == before {
        continue;
      }
      // The overlay writes the clipboard in steps; give it a moment.
      std::thread::sleep(Duration::from_millis(300));
      let mut clipboard =
        arboard::Clipboard::new().context("cannot open the clipboard")?;
      if let Ok(img) = clipboard.get_image() {
        return png_of_rgba(img.width as u32, img.height as u32, &img.bytes)
          .map(Shot::Image);
      }
    }
    Ok(Shot::Cancelled)
  }

  fn png_of_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec())
      .context("the clipboard's image is broken")?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
      .write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
  }
}

/// `chook __screenshot [--area]`: the PNG on stdout for the desktop app,
/// which runs this as a process of its own. Exit code 3: cancelled.
pub fn main(args: &[String]) -> std::process::ExitCode {
  use std::io::Write;
  let area = args.iter().any(|a| a == "--area");
  match screenshot(area) {
    Ok(Shot::Image(bytes)) => {
      let mut out = std::io::stdout().lock();
      if out.write_all(&bytes).and_then(|()| out.flush()).is_err() {
        return std::process::ExitCode::FAILURE;
      }
      std::process::ExitCode::SUCCESS
    }
    Ok(Shot::Cancelled) => {
      eprintln!("cancelled");
      std::process::ExitCode::from(3)
    }
    Err(e) => {
      eprintln!("{e:#}");
      std::process::ExitCode::FAILURE
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn file_uris_are_decoded() {
    assert_eq!(
      file_of_uri("file:///home/me/Pictures/Screenshot%20from%202026.png"),
      Some("/home/me/Pictures/Screenshot from 2026.png".into())
    );
    assert_eq!(
      file_of_uri("file://localhost/tmp/a.png"),
      Some("/tmp/a.png".into())
    );
    assert_eq!(file_of_uri("file://other/tmp/a.png"), None);
    assert_eq!(file_of_uri("https://x/a.png"), None);
    assert_eq!(file_of_uri("file:///bad%zz"), None);
  }

  #[test]
  fn slurp_geometry_is_checked() {
    assert!(valid_geometry("10,20 300x200"));
    assert!(valid_geometry("-1920,0 1920x1080"));
    assert!(!valid_geometry("300x200"));
    assert!(!valid_geometry("10,20 0x200"));
    assert!(!valid_geometry("10,20 300x200; rm -rf"));
  }
}
