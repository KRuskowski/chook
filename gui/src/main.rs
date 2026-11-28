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

use chook_gui::app::App;
use chook_gui::model::Incoming;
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

/// Everything the window callbacks share.
struct State {
  app: App,
  conn: Option<Connection>,
  args: Args,
  recent_file: Option<PathBuf>,
  clipboard: Box<dyn Clipboard>,
  mods: winit::keyboard::ModifiersState,
  started: Instant,
  wake: Wake,
}

impl State {
  fn recent(&self) -> Vec<PathBuf> {
    self
      .recent_file
      .as_deref()
      .map(start::load_recent)
      .unwrap_or_default()
  }

  /// Starts chook in `dir`; back to the folder choice if that fails.
  fn open(&mut self, dir: &Path) {
    self.conn = None;
    let Some(chook) = start::find_chook(self.args.chook.as_deref()) else {
      let why = match &self.args.chook {
        Some(p) => format!("no chook program at {}", p.display()),
        None => "chook was not found next to chook-gui or on PATH; \
                 pass --chook PATH"
          .to_string(),
      };
      self.app.back_to_choice(self.recent(), Some(why));
      return;
    };
    match Connection::spawn(
      &chook,
      dir,
      &self.args.serve_args,
      self.wake.clone(),
    ) {
      Ok(conn) => {
        self.conn = Some(conn);
        self.app.start_session(dir);
        if let Some(file) = &self.recent_file {
          let list = start::remember(&self.recent(), dir);
          let _ = start::save_recent(file, &list);
        }
      }
      Err(e) => {
        let why = format!("cannot start {}: {e}", chook.display());
        self.app.back_to_choice(self.recent(), Some(why));
      }
    }
  }

  /// Moves lines from the server to the app and requests back.
  fn exchange(&mut self) {
    if let Some(dir) = self.app.open_request.take() {
      self.open(&dir);
    }
    if self.app.close_request {
      self.app.close_request = false;
      if let Some(mut c) = self.conn.take() {
        c.close(Duration::from_secs(3));
      }
      self.app.back_to_choice(self.recent(), None);
      return;
    }
    let Some(conn) = self.conn.as_mut() else {
      return;
    };
    let mut incoming = conn.drain();
    for i in &mut incoming {
      if let Incoming::Closed(why) = i {
        // Give the process a moment to report how it ended.
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
          if let Some(status) = conn.exit_status() {
            *why = format!("chook serve ended: {status}");
            break;
          }
          std::thread::sleep(Duration::from_millis(20));
        }
      }
    }
    self.app.pump(incoming);
    for request in self.app.outbox() {
      if conn.send(&request).is_err() {
        break;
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
  if args.reduced_motion {
    app.set_reduced_motion(true);
  }
  let state = Rc::new(RefCell::new(State {
    app,
    conn: None,
    args,
    recent_file,
    clipboard: Box::new(SystemClipboard::new()),
    mods: Default::default(),
    started: Instant::now(),
    wake,
  }));
  if let Some(dir) = dir {
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    state.borrow_mut().open(&dir);
  }

  let s = |st: &Rc<RefCell<State>>| st.clone();
  let (s1, s2, s3, s4, s5, s6, s7) = (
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
      let size = win.renderer.size();
      let app = &mut st.app;
      if app.frame(size, dt) {
        // Eased scrolling, an animation: the next frame follows at once.
        win.request_redraw();
      }
      if let Some(secs) = app.next_expiry() {
        win.redraw_after(Duration::from_secs_f32(secs.max(0.0) + 0.01));
      }
      // The chick's next pose (a dozen a second while chook works).
      if let Some(secs) = app.next_pose() {
        win.redraw_after(Duration::from_secs_f32(secs.max(0.0) + 0.001));
      }
      let bg = app.theme.colors.background;
      win
        .renderer
        .set_clear_color(bg.0 as f64, bg.1 as f64, bg.2 as f64, 1.0);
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
    .on_scroll(move |_, delta, _| {
      let mut st = s7.borrow_mut();
      let dy = match delta {
        MouseScrollDelta::LineDelta(_, y) => -y * 48.0,
        MouseScrollDelta::PixelDelta(p) => -p.y as f32,
      };
      let pos = st.app.interaction.mouse_pos;
      st.app.scroll(pos, dy);
    })
    .run()?;

  // The window is gone: let the engine stop its helpers and exit.
  let mut st = state.borrow_mut();
  st.app.model.shutdown();
  let requests = st.app.outbox();
  if let Some(conn) = st.conn.as_mut() {
    for r in &requests {
      let _ = conn.send(r);
    }
    conn.close(Duration::from_secs(5));
  }
  Ok(())
}
