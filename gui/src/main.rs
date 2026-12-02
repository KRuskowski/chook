//! `chook-gui [DIR] [--chook PATH] [-- SERVE-OPTIONS]`: the window. It
//! owns the connection to `chook serve --stdio` and forwards between it
//! and the app; everything else is in the library.

// No console window next to the app on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chook_gui::app::{App, GlueRequest};
use chook_gui::glue::{Jobs, SystemCli};
use chook_gui::hub::Hub;
use chook_gui::picker::SystemPicker;
use chook_gui::projects::Launch;
use chook_gui::rpc::{Connection, Wake};
use chook_gui::start::{self, Args};
use gloomy_app::GloomyApp;
use gloomy_core::clipboard::{Clipboard, SystemClipboard};
use gloomy_core::cursor::cursor_icon_at;
use gloomy_core::input::{InputEvent, Modifiers};
use gloomy_core::{Vec2, compute_layout};
use winit::event::{ElementState, MouseButton, MouseScrollDelta};

const WIDTH: u32 = 1100;
const HEIGHT: u32 = 780;

/// What a job of the glue (a screenshot) came to.
enum Done {
  /// A screenshot: the PNG, None when the user cancelled.
  Screenshot(Result<Option<Vec<u8>>, String>),
}

/// Takes a screenshot through `chook __screenshot`, which asks the
/// desktop (its portal, grim, maim, the snipping overlay).
fn screenshot(chook: &Path, area: bool) -> Result<Option<Vec<u8>>, String> {
  let mut cmd = std::process::Command::new(chook);
  cmd.arg("__screenshot");
  if area {
    cmd.arg("--area");
  }
  let out = cmd
    .stdin(std::process::Stdio::null())
    .output()
    .map_err(|e| format!("cannot start {}: {e}", chook.display()))?;
  match out.status.code() {
    Some(0) if !out.stdout.is_empty() => Ok(Some(out.stdout)),
    Some(3) => Ok(None),
    _ => {
      let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
      Err(if why.is_empty() {
        "the screenshot failed".to_string()
      } else {
        format!("no screenshot: {why}")
      })
    }
  }
}

/// Everything the window callbacks share.
struct State {
  app: App,
  hub: Hub,
  args: Args,
  recent_file: Option<PathBuf>,
  settings_file: Option<PathBuf>,
  clipboard: Box<dyn Clipboard>,
  mods: winit::keyboard::ModifiersState,
  started: Instant,
  wake: Wake,
  /// The dialogs and `chook config` commands.
  jobs: Jobs,
  /// The glue's jobs report here.
  done_tx: std::sync::mpsc::Sender<Done>,
  done_rx: std::sync::mpsc::Receiver<Done>,
}

impl State {
  fn recent(&self) -> Vec<PathBuf> {
    self
      .recent_file
      .as_deref()
      .map(start::load_recent)
      .unwrap_or_default()
  }

  /// Starts and stops the sessions' chook processes, moves lines from
  /// them to the app and requests back, and saves the app's files.
  fn exchange(&mut self) {
    let State {
      app,
      hub,
      args,
      wake,
      jobs,
      ..
    } = self;
    let find = || {
      start::find_chook(args.chook.as_deref()).ok_or_else(|| {
        match &args.chook {
          Some(p) => format!("no chook program at {}", p.display()),
          None => "chook was not found next to chook-gui or on PATH; pass \
                 --chook PATH"
            .to_string(),
        }
      })
    };
    let mut spawn = |launch: &Launch| -> Result<Connection, String> {
      let chook = find()?;
      Connection::spawn(&chook, launch, &args.serve_args, wake.clone())
        .map_err(|e| format!("cannot start {}: {e}", chook.display()))
    };
    // `chook project` commands and the list of saved projects run as
    // jobs, off the window's thread (see `glue.rs`).
    jobs.start(app);
    let mut project = |_: &[String]| -> Result<String, String> {
      Err("not on the window's thread".into())
    };
    let opened = hub.exchange(app, &mut spawn, &mut project);
    if let Some(file) = &self.recent_file
      && !opened.is_empty()
    {
      let mut list = self.recent();
      for dir in &opened {
        list = start::remember(&list, dir);
      }
      let _ = start::save_recent(file, &list);
      self.app.recent = list;
    }
    if std::mem::take(&mut self.app.settings_changed)
      && let Some(file) = &self.settings_file
    {
      let _ = start::save_settings(file, &self.app.settings);
    }
    self.jobs();
  }

  /// Starts what the app asked the glue for, each on a thread of its
  /// own (the dialogs block), and hands back what finished.
  fn jobs(&mut self) {
    self.jobs.start(&mut self.app);
    self.jobs.finish(&mut self.app);
    for req in std::mem::take(&mut self.app.glue) {
      let tx = self.done_tx.clone();
      let wake = self.wake.clone();
      match req {
        GlueRequest::OpenUrl(url) => {
          if let Err(e) =
            gloomy_core::links::open_url_with_schemes(&url, &["http", "https"])
          {
            self.app.glue_failed(&format!("{e}"));
          }
        }
        GlueRequest::Screenshot { area } => {
          let Some(chook) = start::find_chook(self.args.chook.as_deref())
          else {
            self
              .app
              .glue_failed("chook was not found, so no screenshot");
            continue;
          };
          std::thread::spawn(move || {
            let _ = tx.send(Done::Screenshot(screenshot(&chook, area)));
            wake();
          });
        }
        GlueRequest::OpenFile(path) => {
          let mut cmd =
            gloomy_core::links::open_command(&path.to_string_lossy());
          match cmd.spawn() {
            Ok(mut child) => {
              std::thread::spawn(move || {
                let _ = child.wait();
              });
            }
            Err(e) => self
              .app
              .glue_failed(&format!("cannot open {}: {e}", path.display())),
          }
        }
        // The jobs took these.
        GlueRequest::PickFiles
        | GlueRequest::PickFolder { .. }
        | GlueRequest::Config(_)
        | GlueRequest::Version(_)
        | GlueRequest::ProviderModels(_) => {}
      }
    }
    while let Ok(done) = self.done_rx.try_recv() {
      match done {
        Done::Screenshot(Ok(Some(png))) => {
          let name = format!(
            "screenshot-{}.png",
            std::time::SystemTime::now()
              .duration_since(std::time::UNIX_EPOCH)
              .map(|d| d.as_secs())
              .unwrap_or(0)
          );
          self.app.attach_bytes(&name, png);
        }
        Done::Screenshot(Ok(None)) => {}
        Done::Screenshot(Err(why)) => self.app.glue_failed(&why),
      }
    }
  }
}

fn main() -> ExitCode {
  let args = match start::parse_args(std::env::args_os().skip(1)) {
    Ok(a) => a,
    Err(e) => {
      eprintln!("chook-gui: {e}\n\n{}", start::USAGE);
      return ExitCode::from(2);
    }
  };
  if args.help {
    print!("{}", start::USAGE);
    return ExitCode::SUCCESS;
  }
  if args.version {
    println!("chook-gui {}", env!("CARGO_PKG_VERSION"));
    return ExitCode::SUCCESS;
  }
  // A chook update downloaded in the background is put in place by the
  // chook next to the app (not one chosen with --chook or from PATH), and
  // the new app starts instead of this one.
  if args.chook.is_none() {
    let exe = std::env::current_exe().ok();
    let beside = start::locate_chook(
      None,
      exe.as_deref().and_then(Path::parent),
      None,
      Path::is_file,
    );
    let raw: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(chook) = beside
      && chook_gui::update::apply_at_start(&chook, &raw)
    {
      return ExitCode::SUCCESS;
    }
  }
  chook_gui::update::mark_running();
  match run(args) {
    Ok(()) => ExitCode::SUCCESS,
    Err(e) => {
      eprintln!("chook-gui: {e:#}");
      ExitCode::FAILURE
    }
  }
}

fn run(args: Args) -> anyhow::Result<()> {
  let size = Vec2::new(WIDTH as f32, HEIGHT as f32);
  let recent_file = start::recent_file();
  let recent = recent_file
    .as_deref()
    .map(start::load_recent)
    .unwrap_or_default();
  let dir = args.dir.clone();
  let mut window = GloomyApp::new()
    .with_title("chook")
    .with_size(WIDTH, HEIGHT)
    .with_app_id("chook-gui");
  if let Some((rgba, w, h)) = chook_gui::icon_rgba() {
    window = window.with_window_icon(rgba, w, h);
  }
  // The reader threads wake the window when chook serve writes.
  let waker = window.waker()?;
  let wake: Wake = Arc::new(move || waker.wake());
  let mut app = App::choose(size, recent);
  // Up and Down in the composer: what was sent, here and in the
  // terminal chat (they share the file).
  app.history = chook_protocol::history::History::load(
    chook_gui::update::chook_data_dir().map(|d| d.join("history.txt")),
  );
  if args.reduced_motion {
    app.set_reduced_motion(true);
  }
  let settings_file = start::settings_file();
  if let Some(file) = &settings_file {
    app.settings = start::load_settings(file);
  }
  app.theme = app.settings.theme.theme();
  if app.settings.reduced_motion {
    app.set_reduced_motion(true);
  }
  // chook's settings: the start screen says when no provider is set up.
  app.load_config();
  let jobs = Jobs::new(
    Arc::new(SystemPicker::new()),
    Arc::new(SystemCli {
      chosen: args.chook.clone(),
    }),
    wake.clone(),
  );
  if let Some(dir) = dir {
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    app.open_request = Some(Launch::folder(&dir));
  }
  let (done_tx, done_rx) = std::sync::mpsc::channel();
  let state = Rc::new(RefCell::new(State {
    app,
    hub: Hub::new(),
    args,
    recent_file,
    settings_file,
    clipboard: Box::new(SystemClipboard::new()),
    mods: Default::default(),
    started: Instant::now(),
    wake,
    jobs,
    done_tx,
    done_rx,
  }));
  state.borrow_mut().exchange();

  let s = |st: &Rc<RefCell<State>>| st.clone();
  let (s1, s2, s3, s4, s5, s6, s7, s8) = (
    s(&state),
    s(&state),
    s(&state),
    s(&state),
    s(&state),
    s(&state),
    s(&state),
    s(&state),
  );
  window
    .on_draw(move |win, ctx| {
      let mut st = s1.borrow_mut();
      st.exchange();
      let dt = ctx.dt.min(0.25);
      // The user's zoom (Ctrl+= / Ctrl+-), on top of the desktop's
      // scale; the app lays out in the zoomed window's logical pixels.
      let zoom = st.app.window_zoom(win.unzoomed_size());
      win.set_zoom(ctx.queue, zoom);
      let size = win.renderer.size();
      let app = &mut st.app;
      if app.frame(size, dt) {
        // Eased scrolling, an animation: the next frame follows at once.
        win.request_redraw();
      }
      if let Some(secs) = app.next_expiry() {
        win.redraw_after(Duration::from_secs_f32(secs.max(0.0) + 0.01));
      }
      // The clock of a chook that is starting.
      if let Some(secs) = app.next_second() {
        win.redraw_after(Duration::from_secs_f32(secs));
      }
      // The workspaces again, while their sizes are being measured.
      if let Some(secs) = app.next_poll() {
        win.redraw_after(Duration::from_secs_f32(secs + 0.01));
      }
      // The chick's next pose (a dozen a second while chook works).
      if let Some(secs) = app.next_pose() {
        win.redraw_after(Duration::from_secs_f32(secs.max(0.0) + 0.001));
      }
      let bg = app.theme.colors.background;
      win
        .renderer
        .set_clear_color(bg.0 as f64, bg.1 as f64, bg.2 as f64, 1.0);
      // Spinners turn on the app's clock; while one is on screen gloomy
      // draws the next frame a sixtieth of a second later, and stops
      // when none is.
      app.sync_renderer(&mut win.renderer);
      gloomy_core::render_ui(
        &app.ui,
        &mut win.renderer,
        ctx.device,
        ctx.queue,
        Some(&app.interaction),
        None,
      );
      if let Some(layer) = &mut app.overlay {
        compute_layout(layer, 0.0, 0.0, size.x, size.y);
        gloomy_core::ui::render_overlay(
          layer,
          &mut win.renderer,
          ctx.device,
          ctx.queue,
          Some(&app.interaction),
        );
      }
      // The input method's window at the caret of the focused field.
      let tree = if app.modal() || app.popover_open() {
        app.overlay.as_ref().unwrap_or(&app.ui)
      } else {
        &app.ui
      };
      win.update_text_input(tree, &app.interaction);
      // The next frames: caret blink, a tooltip that is about to show.
      if let Some(t) = app.interaction.next_caret_change(ctx.now) {
        win.redraw_at(t);
      }
      if let Some(t) = app.tooltips.next_change(ctx.now) {
        win.redraw_at(t);
      }
    })
    .on_modifiers_changed(move |_, m| s2.borrow_mut().mods = m.state())
    .on_keyboard_input(move |win, ev| {
      let mut st = s3.borrow_mut();
      let mods = st.mods;
      if let Some(ev) = InputEvent::from_winit(&ev, mods) {
        let State { app, clipboard, .. } = &mut *st;
        app.input(&ev, clipboard.as_mut());
      }
      st.exchange();
      win.window.request_redraw();
    })
    .on_ime(move |_, ime| {
      let mut st = s4.borrow_mut();
      if let Some(ev) = InputEvent::from_winit_ime(&ime) {
        let State { app, clipboard, .. } = &mut *st;
        app.input(&ev, clipboard.as_mut());
      }
    })
    .on_cursor_move(move |win, x, y| {
      let mut st = s5.borrow_mut();
      let pos = Vec2::new(x, y);
      st.app.pointer_move(pos);
      let app = &st.app;
      win.set_cursor_icon(cursor_icon_at(
        &app.ui,
        app.overlay.as_ref(),
        &app.interaction,
        pos,
      ));
    })
    .on_mouse_input(move |_, state, button| {
      let mut st = s6.borrow_mut();
      let now = st.started.elapsed().as_millis() as u64;
      let mods = Modifiers::from_winit(st.mods);
      let pos = st.app.interaction.mouse_pos;
      match (button, state) {
        (MouseButton::Right, ElementState::Pressed) => st.app.right_click(pos),
        (MouseButton::Left, ElementState::Pressed) => {
          let State { app, clipboard, .. } = &mut *st;
          app.pointer_down(pos, mods, now, clipboard.as_mut());
        }
        (MouseButton::Left, ElementState::Released) => st.app.pointer_up(pos),
        _ => return,
      }
      st.exchange();
    })
    .on_file_drop(move |win, drop| {
      let mut st = s8.borrow_mut();
      st.app.file_drop(drop);
      st.exchange();
      win.window.request_redraw();
    })
    .on_scroll(move |_, delta, _| {
      let mut st = s7.borrow_mut();
      let (dx, dy) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (-x * 48.0, -y * 48.0),
        MouseScrollDelta::PixelDelta(p) => (-p.x as f32, -p.y as f32),
      };
      // Ctrl and the wheel zoom, as in a web browser.
      if st.mods.control_key() {
        st.app.zoom_wheel(dy);
        return;
      }
      // Shift turns the wheel sideways (an editor with long lines).
      let (dx, dy) = if st.mods.shift_key() && dx == 0.0 {
        (dy, 0.0)
      } else {
        (dx, dy)
      };
      let pos = st.app.interaction.mouse_pos;
      st.app.scroll_by(pos, Vec2::new(dx, dy));
    })
    .run()
    .map_err(|e| {
      // The window, not chook: a desktop closes the connection of a
      // window that stopped answering (the app keeps its own thread
      // free of chook for this reason).
      anyhow::anyhow!("the window's connection to the desktop ended: {e}")
    })?;

  // The window is gone: let every engine stop its helpers and exit.
  let mut st = state.borrow_mut();
  let State { app, hub, .. } = &mut *st;
  hub.shutdown(app, Duration::from_secs(5));
  Ok(())
}
