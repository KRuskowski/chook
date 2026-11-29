//! The desktop portal's Screenshot request against a mock portal on a
//! private D-Bus (a `dbus-daemon` this test starts and stops itself), so
//! no dialog ever opens on a real desktop. The bus has a configuration of
//! its own without service folders, and its environment holds no display:
//! it can never start the system's real portal. Linux only; without
//! `dbus-daemon` the test says so and passes.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chook_core::capture::{Shot, portal_screenshot};
use dbus::Message;
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::blocking::Connection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::MatchRule;

/// A private bus, stopped when dropped (only this child of ours).
struct Bus {
  child: Child,
  address: String,
  _dir: tempfile::TempDir,
}

impl Bus {
  fn start() -> Option<Bus> {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("bus");
    // No <servicedir>: nothing is ever started on this bus.
    let config = dir.path().join("bus.conf");
    std::fs::write(
      &config,
      format!(
        "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus \
         Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/\
         dbus/1.0/busconfig.dtd\">\n<busconfig>\n<type>session</type>\n\
         <listen>unix:path={}</listen>\n<auth>EXTERNAL</auth>\n\
         <policy context=\"default\"><allow send_destination=\"*\" \
         eavesdrop=\"true\"/><allow eavesdrop=\"true\"/>\
         <allow own=\"*\"/></policy>\n</busconfig>\n",
        socket.display()
      ),
    )
    .unwrap();
    let mut cmd = Command::new("dbus-daemon");
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
      cmd.env("PATH", path);
    }
    let mut child = cmd
      .arg(format!("--config-file={}", config.display()))
      .arg("--nofork")
      .arg("--print-address=1")
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .spawn()
      .ok()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
      .read_line(&mut line)
      .ok()?;
    Some(Bus {
      child,
      address: line.trim().to_string(),
      _dir: dir,
    })
  }
}

impl Drop for Bus {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

/// What the mock portal answers, and what it was asked.
#[derive(Default)]
struct Script {
  /// The `Response` code: 0 taken, 1 cancelled.
  code: u32,
  uri: Option<String>,
  /// `interactive` of the last request.
  interactive: Option<bool>,
  /// `parent_window` of the last request.
  parent: Option<String>,
}

/// Owns `org.freedesktop.portal.Desktop` on the bus and answers
/// Screenshot requests as `script` says, on a thread, until `stop`.
fn mock_portal(
  address: &str,
  script: Arc<Mutex<Script>>,
  stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
  let address = address.to_string();
  let (ready_tx, ready_rx) = std::sync::mpsc::channel();
  let thread = std::thread::spawn(move || {
    let conn = Connection::new_address(&address).unwrap();
    conn
      .request_name("org.freedesktop.portal.Desktop", false, true, true)
      .unwrap();
    conn.start_receive(
      MatchRule::new_method_call(),
      Box::new(move |msg: Message, conn: &Connection| {
        if msg.member().as_deref() != Some("Screenshot") {
          return true;
        }
        let (parent, options): (String, PropMap) = msg.read2().unwrap();
        let token = options["handle_token"].0.as_str().unwrap().to_string();
        let interactive = options
          .get("interactive")
          .and_then(|v| v.0.as_u64())
          .map(|v| v != 0);
        let sender = msg.sender().unwrap().to_string();
        let sender = sender.trim_start_matches(':').replace('.', "_");
        let handle =
          format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let (code, uri) = {
          let mut s = script.lock().unwrap();
          s.interactive = interactive;
          s.parent = Some(parent);
          (s.code, s.uri.clone())
        };
        let reply = msg
          .method_return()
          .append1(dbus::Path::from(handle.clone()));
        conn.send(reply).unwrap();
        let mut results: PropMap = HashMap::new();
        if let Some(uri) = uri {
          results
            .insert("uri".into(), Variant(Box::new(uri) as Box<dyn RefArg>));
        }
        let signal = Message::new_signal(
          handle,
          "org.freedesktop.portal.Request",
          "Response",
        )
        .unwrap()
        .append2(code, results);
        conn.send(signal).unwrap();
        true
      }),
    );
    ready_tx.send(()).unwrap();
    while !stop.load(Ordering::SeqCst) {
      conn.process(Duration::from_millis(50)).unwrap();
    }
  });
  ready_rx.recv().unwrap();
  thread
}

#[test]
fn the_portal_screenshot_is_read_from_the_file_it_names() {
  let Some(bus) = Bus::start() else {
    eprintln!("no dbus-daemon here; the portal test is skipped");
    return;
  };
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("Screenshot from today.png");
  std::fs::write(&file, b"\x89PNG\r\n\x1a\nnot much of a picture").unwrap();
  let uri =
    format!("file://{}", file.display().to_string().replace(' ', "%20"));
  let script = Arc::new(Mutex::new(Script {
    code: 0,
    uri: Some(uri),
    ..Script::default()
  }));
  let stop = Arc::new(AtomicBool::new(false));
  let portal =
    mock_portal(&bus.address, Arc::clone(&script), Arc::clone(&stop));

  // Taken, with an area: the portal is asked to let the user choose.
  let shot =
    portal_screenshot(Some(&bus.address), true, Duration::from_secs(10))
      .unwrap();
  assert_eq!(shot, Shot::Image(std::fs::read(&file).unwrap()));
  assert_eq!(script.lock().unwrap().interactive, Some(true));
  assert_eq!(script.lock().unwrap().parent.as_deref(), Some(""));

  // The whole screen.
  portal_screenshot(Some(&bus.address), false, Duration::from_secs(10))
    .unwrap();
  assert_eq!(script.lock().unwrap().interactive, Some(false));

  // Cancelled by the user.
  {
    let mut s = script.lock().unwrap();
    s.code = 1;
    s.uri = None;
  }
  let shot =
    portal_screenshot(Some(&bus.address), true, Duration::from_secs(10))
      .unwrap();
  assert_eq!(shot, Shot::Cancelled);

  // Failed.
  script.lock().unwrap().code = 2;
  let e = portal_screenshot(Some(&bus.address), true, Duration::from_secs(10))
    .unwrap_err();
  assert!(e.to_string().contains("could not take"), "{e}");

  stop.store(true, Ordering::SeqCst);
  portal.join().unwrap();
}

#[test]
fn without_a_portal_on_the_bus_it_is_an_error() {
  let Some(bus) = Bus::start() else {
    eprintln!("no dbus-daemon here; the portal test is skipped");
    return;
  };
  let e = portal_screenshot(Some(&bus.address), true, Duration::from_secs(5))
    .unwrap_err();
  let text = format!("{e:#}");
  assert!(
    text.contains("ServiceUnknown")
      || text.contains("not provided")
      || text.contains("was not provided by any"),
    "{text}"
  );
}
