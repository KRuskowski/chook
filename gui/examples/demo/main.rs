//! Records the frames of the README's demo GIF (docs/assets/gui-demo.gif):
//! `cargo run --example demo -- OUT_DIR`, or `scripts/demo/record-gui.sh`,
//! which also builds the GIF.
//!
//! It drives the real app (model, views, keys, clicks) against a scripted
//! engine (`engine.rs`) that speaks the protocol of `chook serve --stdio`,
//! and renders every frame headlessly on a software adapter, as the
//! snapshot tests do. No window is opened. Time is a fixed step per
//! frame, the caret does not blink and tooltips stay away, so every run
//! gives the same frames with the same timing (glyph edges can differ by
//! a few shades between runs, as in the snapshots). Linux: the demo's
//! home folder is set through `HOME`.
//!
//! OUT_DIR gets one PNG per distinct frame and `frames.ffconcat`, which
//! gives ffmpeg each frame's duration. The pointer and the key captions
//! are painted by the recorder, not by the app.

mod engine;
mod notes;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chook_gui::app::{App, ConfigJob, GlueRequest};
use chook_gui::ui;
use chook_gui::view;
use engine::Engine;
use gloomy_core::clipboard::MemoryClipboard;
use gloomy_core::input::{InputEvent, Modifiers};
use gloomy_core::layout_engine::set_bounds;
use gloomy_core::style::BoxStyle;
use gloomy_core::{
  Direction, HeadlessConfig, HeadlessRenderer, Layout, Vec2, Widget,
};
use image::RgbaImage;

const W: u32 = 1100;
const H: u32 = 700;
/// Seconds per frame.
const DT: f64 = 0.05;
/// Fonts for what the embedded ones lack (`↳`, `◌`, emoji): Debian's
/// `fonts-dejavu-core` and `fonts-noto-color-emoji`. `CHOOK_DEMO_FONTS`
/// (paths separated by `:`) names others.
const FALLBACK_FONTS: [&str; 2] = [
  "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
  "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
];
/// Give up on a wait after this many seconds of recording time.
const PATIENCE: f64 = 30.0;

fn main() -> anyhow::Result<()> {
  let out = std::env::args_os()
    .nth(1)
    .map(PathBuf::from)
    .ok_or_else(|| anyhow::anyhow!("usage: demo OUT_DIR"))?;
  std::fs::create_dir_all(&out)?;
  // A home folder of the demo's own, so `~/projects/coop` exists and no
  // path of the recording machine shows. Set before any thread starts.
  let home = std::path::absolute(out.join("home"))?;
  std::fs::create_dir_all(home.join("projects/coop"))?;
  std::fs::create_dir_all(home.join("projects/calc"))?;
  // SAFETY: no other thread runs yet.
  unsafe { std::env::set_var("HOME", &home) };
  // The embedded fonts, plus the fallbacks named here (arrows, emoji),
  // whatever else the machine has installed.
  gloomy_core::fonts::set_system_fallback(false);
  let fonts = std::env::var("CHOOK_DEMO_FONTS")
    .unwrap_or_else(|_| FALLBACK_FONTS.join(":"));
  for path in fonts.split(':').filter(|p| !p.is_empty()) {
    match std::fs::read(path) {
      Ok(data) => {
        gloomy_core::fonts::add_fallback_font(path, &data)
          .map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
      }
      Err(e) => eprintln!("warning: no fallback font {path}: {e}"),
    }
  }

  let mut d = Director::new(&out, home)?;
  story(&mut d);
  d.finish()?;
  Ok(())
}

/// What happens, and how long each moment stays on screen.
fn story(d: &mut Director) {
  use chook_gui::model::Dialog;

  // The start screen; the project is one of the recent folders.
  d.wait(0.6);
  d.click("recent:0");
  d.until("chook to start", |a| a.model.ready());
  // The splash: the chick hops in, a chicken fact, the sandbox.
  d.wait(0.6);

  // A job of several steps: the task list, a change that asks first in
  // a card right in the conversation, the tests running live.
  d.type_text("Henrietta shows 0 eggs. Fix and test it");
  d.key("enter", None);
  d.until("the approval", |a| a.model.approval().is_some());
  d.wait(0.9);
  d.click("approve:y");
  d.until("the answer", |a| !a.model.busy());
  d.wait(0.8);

  // The file named on a line of work opens in the editor, beside the
  // conversation; a search marks every match.
  d.close_toasts();
  d.scroll_conversation(-260.0);
  d.wait(0.4);
  d.click_link("chook-file:api/src/eggs.rs");
  d.until("the file", |a| {
    a.editor
      .as_ref()
      .and_then(|p| p.tab())
      .is_some_and(|t| !t.loading)
  });
  d.wait(1.0);
  d.key("ctrl+f", Some("Ctrl+F"));
  d.wait(0.3);
  d.type_text("today");
  d.wait(1.4);
  // Esc closes the search, Esc again puts the editor away (its tabs
  // stay).
  d.key("escape", Some("Esc"));
  d.wait(0.3);
  d.key("escape", Some("Esc"));
  d.wait(0.5);
  // Its notice ("Kept: Ctrl+E opens it again") would cover the table.
  d.close_toasts();

  // The memory: thousands of notes, the layers and filters on the left,
  // a table that sorts, the note on the right, several at once.
  d.click("memory");
  d.until("the notes", |a| {
    a.model.memory().is_some_and(|v| v.total.is_some())
  });
  d.wait(1.0);
  d.click("memfilter:layer:p");
  d.wait(0.8);
  // Newest first.
  d.click("memsort:updated");
  d.wait(0.8);
  d.click("memrow:2");
  d.until("the note", |a| {
    a.model.memory().is_some_and(|v| v.details.is_some())
  });
  d.wait(1.6);
  d.click_with("memrow:5", Modifiers::SHIFT);
  d.wait(1.2);

  // Back to the conversation from any view: the speech bubble.
  d.click(view::BACK_CHAT);
  d.wait(1.0);

  // The sandbox popover: what holds the assistant's commands in.
  d.click("status:sandbox");
  d.until("the sandbox", |a| {
    matches!(&a.model.dialog, Some(Dialog::Sandbox(_)))
  });
  d.wait(2.1);
  d.key("escape", Some("Esc"));
  d.wait(0.3);

  // About: the versions, from the menu.
  d.click("app-menu");
  d.wait(0.4);
  d.click("settings:about");
  d.until("the versions", |a| a.about.report.is_some());
  d.wait(2.6);
}

/// Plays the story: the app, the scripted engine, the clock and the
/// frames.
struct Director {
  app: App,
  /// The scripted engine of each session.
  engines: std::collections::HashMap<u64, Engine>,
  home: PathBuf,
  clip: MemoryClipboard,
  renderer: HeadlessRenderer,
  out: PathBuf,
  /// Seconds since the start.
  t: f64,
  rng: u64,
  /// Where the pointer is drawn, if it is shown.
  pointer: Option<Vec2>,
  /// A click's ring: where and when.
  ring: Option<(Vec2, f64)>,
  /// The caption of the last key and until when it shows.
  caption: Option<(String, f64)>,
  /// The frames so far: file and duration in seconds.
  frames: Vec<(String, f64)>,
  last: Option<Vec<u8>>,
}

impl Director {
  fn new(out: &Path, home: PathBuf) -> anyhow::Result<Director> {
    let size = Vec2::new(W as f32, H as f32);
    let recent = ["~/projects/coop", "~/projects/calc", "~/notes"]
      .map(PathBuf::from)
      .to_vec();
    let mut app = App::choose(size, recent);
    quiet(&mut app);
    // The build as a release has it, the same in every recording.
    app.gui_build.commit = None;
    app.gui_build.date = Some("2026-12-01".into());
    // 2026-11-28 10:20 +01:00, for the workspaces' ages.
    app.now_override = Some(1_795_857_600);
    let renderer = HeadlessRenderer::new(HeadlessConfig {
      width: W,
      height: H,
      force_fallback_adapter: true,
      ..Default::default()
    })?;
    eprintln!("adapter: {}", renderer.adapter_info().name);
    Ok(Director {
      app,
      engines: std::collections::HashMap::new(),
      home,
      clip: MemoryClipboard::new(),
      renderer,
      out: out.to_path_buf(),
      t: 0.0,
      rng: 11,
      pointer: None,
      ring: None,
      caption: None,
      frames: Vec::new(),
      last: None,
    })
  }

  /// A pseudo-random number in `0..1`, the same every recording.
  fn random(&mut self) -> f64 {
    self.rng = self
      .rng
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    (self.rng >> 33) as f64 / (1u64 << 31) as f64
  }

  /// What the window's hub does between the sessions and their `chook
  /// serve`: starts a scripted engine for each chosen folder, ends
  /// those of closed tabs, moves lines both ways.
  fn exchange(&mut self) {
    for (id, launch) in self.app.take_open_requests() {
      // The folder as the user knows it, `~/projects/coop`.
      let shown = match launch.dir.strip_prefix(&self.home) {
        Ok(rest) => Path::new("~").join(rest),
        Err(_) => launch.dir.clone(),
      };
      self
        .app
        .session_started(id, &chook_gui::projects::Launch::folder(&shown));
      quiet(&mut self.app);
      let root = shown.to_string_lossy().into_owned();
      self.engines.insert(id, Engine::at(&root, 1.0));
    }
    for (id, _) in self.app.take_closed() {
      self.engines.remove(&id);
    }
    // Lines that answer at once arrive in the same frame.
    for _ in 0..8 {
      let mut quiet = true;
      for id in self.app.session_ids() {
        let Some(engine) = self.engines.get_mut(&id) else {
          continue;
        };
        let incoming = engine.poll(self.t);
        quiet &= incoming.is_empty();
        if !incoming.is_empty() {
          self.app.pump_session(id, incoming);
        }
        let requests = self.app.take_outbox_of(id);
        quiet &= requests.is_empty();
        let engine = self.engines.get_mut(&id).expect("still there");
        for r in requests {
          let line = serde_json::to_string(&r).expect("a request");
          engine.request(&line, self.t);
        }
      }
      if quiet {
        break;
      }
    }
  }

  /// What the window's glue would run (`chook version --json`, `chook
  /// config show --json`), answered as chook would.
  fn glue(&mut self) {
    for req in std::mem::take(&mut self.app.glue) {
      match req {
        GlueRequest::Version(check) => {
          self.app.version_done(check, Ok(version_report()));
        }
        GlueRequest::Config(ConfigJob::Show) => {
          let report = serde_json::json!({
            "file": "~/.config/chook/config.toml", "exists": true,
            "selected": "work"});
          self
            .app
            .config_done(ConfigJob::Show, Ok(report.to_string()));
        }
        other => panic!("the demo has no answer for {other:?}"),
      }
    }
  }

  /// One frame: time moves on, the app takes what arrived and is drawn.
  fn step(&mut self) {
    self.t += DT;
    self.exchange();
    self.glue();
    let size = Vec2::new(W as f32, H as f32);
    self.app.frame(size, DT as f32);
    self.render();
  }

  fn wait(&mut self, secs: f64) {
    let end = self.t + secs;
    while self.t + DT / 2.0 < end {
      self.step();
    }
  }

  /// Frames until `done` holds.
  fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
    let end = self.t + PATIENCE;
    let from = self.t;
    // The pointer has done its part.
    self.hide_pointer();
    while !done(&self.app) {
      assert!(self.t < end, "waited in vain for {what}");
      self.step();
    }
    if std::env::var_os("DEMO_TIMES").is_some() {
      eprintln!("{:5.1} s  {what} (waited {:.1} s)", self.t, self.t - from);
    }
  }

  fn input(&mut self, ev: InputEvent) {
    self.app.input(&ev, &mut self.clip);
    self.exchange();
  }

  /// Types `text` a key at a time, at a typist's uneven pace.
  fn type_text(&mut self, text: &str) {
    self.hide_pointer();
    for c in text.chars() {
      self.input(InputEvent::typed(c));
      let mut frames = 1 + (self.random() * 1.25) as usize;
      if c == ' ' && self.random() < 0.15 {
        frames += 1;
      }
      for _ in 0..frames {
        self.step();
      }
    }
  }

  /// Presses `chord` (`ctrl+m`, `enter`); `caption` shows it on screen.
  fn key(&mut self, chord: &str, caption: Option<&str>) {
    self.hide_pointer();
    let c = gloomy_core::input::Chord::parse(chord).expect("a chord");
    if let Some(text) = caption {
      self.caption = Some((text.to_string(), self.t + 1.1));
    }
    let text = match &c.key {
      gloomy_core::Key::Character(s) if c.mods == Modifiers::NONE => {
        Some(s.clone())
      }
      _ => None,
    };
    self.input(InputEvent::Key {
      key: c.key,
      mods: c.mods,
      text,
    });
    self.step();
  }

  /// The middle of what reports `action`, searched on a grid.
  fn find(&self, action: &str) -> Vec2 {
    let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
    for x in (0..W).step_by(3) {
      for y in (0..H).step_by(3) {
        let p = Vec2::new(x as f32, y as f32);
        if self.app.hit(p).as_deref() == Some(action) {
          lo = lo.min(p);
          hi = hi.max(p);
        }
      }
    }
    assert!(lo.x <= hi.x, "nothing on screen reports {action}");
    (lo + hi) * 0.5
  }

  /// Glides the pointer to `to`.
  fn glide(&mut self, to: Vec2) {
    let from = self
      .pointer
      .unwrap_or(Vec2::new(W as f32 * 0.62, H as f32 * 0.86));
    let n = 12;
    for i in 1..=n {
      let f = i as f32 / n as f32;
      // Smoothstep: starts and ends slowly.
      let e = f * f * (3.0 - 2.0 * f);
      let p = from + (to - from) * e;
      self.pointer = Some(p);
      self.app.pointer_move(p);
      self.step();
    }
  }

  /// The middle of the first (topmost) line whose action is a link to
  /// `url`.
  fn find_link(&self, url: &str) -> Vec2 {
    let mut hits = Vec::new();
    for y in (0..H).step_by(2) {
      for x in (0..W).step_by(2) {
        let p = Vec2::new(x as f32, y as f32);
        let action = self.app.hit(p);
        let link = action
          .as_deref()
          .and_then(gloomy_core::markdown::parse_link_action);
        if link.is_some_and(|(_, u)| u == url) {
          hits.push(p);
        }
      }
    }
    let top = hits.first().expect("a link on screen").y;
    let line: Vec<Vec2> =
      hits.into_iter().filter(|p| p.y < top + 14.0).collect();
    let (lo, hi) = line.iter().fold(
      (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
      |(lo, hi), p| (lo.min(*p), hi.max(*p)),
    );
    (lo + hi) * 0.5
  }

  /// Moves to the link to `url` and clicks it.
  fn click_link(&mut self, url: &str) {
    let to = self.find_link(url);
    self.press(to, Modifiers::NONE);
  }

  /// Turns the wheel over the conversation, `dy` pixels in all
  /// (negative: back up), a bit each frame.
  fn scroll_conversation(&mut self, dy: f32) {
    let at = Vec2::new(W as f32 * 0.5, H as f32 * 0.35);
    let n = 8;
    for _ in 0..n {
      self.app.scroll(at, dy / n as f32);
      self.step();
    }
  }

  /// Moves to what reports `action` and clicks it.
  fn click(&mut self, action: &str) {
    self.click_with(action, Modifiers::NONE);
  }

  /// The same with keys held (Shift, Ctrl).
  fn click_with(&mut self, action: &str, mods: Modifiers) {
    let to = self.find(action);
    self.press(to, mods);
  }

  /// Moves to `to` and clicks there.
  fn press(&mut self, to: Vec2, mods: Modifiers) {
    self.glide(to);
    self.wait(0.25);
    let ms = (self.t * 1000.0) as u64;
    self.app.pointer_down(to, mods, ms, &mut self.clip);
    self.exchange();
    self.ring = Some((to, self.t));
    self.step();
    self.app.pointer_up(to);
    self.exchange();
    self.step();
  }

  /// Sends the notifications on show away, as a click on their × would.
  fn close_toasts(&mut self) {
    let ids: Vec<u64> = self.app.toasts.toasts().iter().map(|t| t.id).collect();
    for id in ids {
      self.app.toasts.dismiss(id);
    }
  }

  fn hide_pointer(&mut self) {
    if self.pointer.take().is_some() {
      self.app.pointer_move(Vec2::new(-100.0, -100.0));
    }
  }

  /// Draws the app, the caption and the pointer, and keeps the frame.
  fn render(&mut self) {
    let size = Vec2::new(W as f32, H as f32);
    let caption = match &self.caption {
      Some((text, until)) if *until > self.t => Some(caption(text, size)),
      _ => None,
    };
    let captioned = caption.is_some();
    let mut overlay = self.app.overlay.take();
    let had_base = overlay.is_some();
    // The caption goes on top as one more child of the app's overlay
    // root rather than around it: gloomy draws each child of the root as
    // a layer of its own, and a root nested in another as one layer, in
    // which a dialog's text would show through a toast.
    let mut appended = false;
    if let Some(c) = caption {
      match &mut overlay {
        Some(Widget::Container {
          layout, children, ..
        }) if layout.direction == Direction::None => {
          children.push(c);
          appended = true;
        }
        _ => {
          overlay = view::stack(overlay.into_iter().chain([c]).collect(), size)
        }
      }
    }
    let mut image = self
      .renderer
      .render_with_overlay(
        &mut self.app.ui,
        overlay.as_mut(),
        Some(&self.app.interaction),
        None,
      )
      .expect("render");
    // The app's own layer back, without the caption.
    if appended && let Some(Widget::Container { children, .. }) = &mut overlay {
      children.pop();
    }
    self.app.overlay = match (overlay, had_base, captioned) {
      (o, true, _) if appended => o,
      (Some(Widget::Container { children, .. }), true, true) => {
        children.into_iter().next()
      }
      (o, true, false) => o,
      _ => None,
    };
    if let Some((at, t0)) = self.ring {
      let age = self.t - t0;
      if age < 0.45 {
        ring(&mut image, at, age as f32 / 0.45);
      }
    }
    if let Some(p) = self.pointer {
      pointer(&mut image, p);
    }
    self.keep(image);
  }

  fn keep(&mut self, image: RgbaImage) {
    if self.last.as_deref() == Some(image.as_raw().as_slice()) {
      if let Some(f) = self.frames.last_mut() {
        f.1 += DT;
      }
      return;
    }
    let name = format!("f{:05}.png", self.frames.len());
    let file = std::fs::File::create(self.out.join(&name)).expect("a file");
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
      std::io::BufWriter::new(file),
      image::codecs::png::CompressionType::Fast,
      image::codecs::png::FilterType::Sub,
    );
    image.write_with_encoder(encoder).expect("write the frame");
    self.frames.push((name, DT));
    self.last = Some(image.into_raw());
  }

  /// Writes `frames.ffconcat`.
  fn finish(&self) -> anyhow::Result<()> {
    let mut list = String::from("ffconcat version 1.0\n");
    for (name, secs) in &self.frames {
      writeln!(list, "file {name}\nduration {secs:.3}")?;
    }
    // The concat demuxer takes the last duration only before another
    // entry.
    if let Some((name, _)) = self.frames.last() {
      writeln!(list, "file {name}")?;
    }
    std::fs::write(self.out.join("frames.ffconcat"), list)?;
    eprintln!(
      "{} frames, {:.1} s, in {}",
      self.frames.len(),
      self.t,
      self.out.display()
    );
    Ok(())
  }
}

/// What `chook version --json` prints for the demo: a release installed
/// as the AppImage, up to date.
fn version_report() -> String {
  serde_json::json!({
    "version": env!("CARGO_PKG_VERSION"),
    "build": {"date": "2026-12-01", "target": "x86_64-unknown-linux-gnu"},
    "protocol_version": chook_protocol::PROTOCOL_VERSION,
    "install": {"kind": "appimage", "label": "the AppImage",
                "automatic": true},
    "update": {"check": true, "checked_at": "2026-11-28T08:02:00+01:00"},
    "data_dir": "~/.local/share/chook",
    "config_file": "~/.config/chook/config.toml"})
  .to_string()
}

/// No caret blinking and no tooltips: they follow the wall clock, and
/// the recording has its own.
fn quiet(app: &mut App) {
  app.interaction.caret.enabled = false;
  app.tooltips.delay = Duration::from_secs(3600);
}

/// The caption of a key, at the bottom on the left, where no dialog
/// reaches.
fn caption(text: &str, size: Vec2) -> Widget {
  let p = view::pal();
  let theme = gloomy_core::Theme::psychotropic();
  let label = ui::label_in(text, 20.0, p.khaki, Some("bold"));
  let (lw, lh) = match &label {
    Widget::Label { width, height, .. } => (*width, *height),
    _ => (60.0, 26.0),
  };
  let pad = 12.0;
  let mut card = ui::container(
    Layout {
      direction: Direction::Row,
      ..Layout::default()
    },
    pad,
    BoxStyle::fill(theme.colors.surface)
      .with_radius(10.0)
      .with_border(p.lavender, 1.5)
      .with_shadow((0.0, 4.0), 14.0, (0.0, 0.0, 0.0, 0.5)),
    vec![label],
  );
  let (w, h) = (lw + 2.0 * pad, lh + 2.0 * pad);
  set_bounds(&mut card, 20.0, size.y - 150.0, w, h);
  let mut root = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![card],
  );
  view::size_root(&mut root, size);
  root
}

/// The arrow pointer: `#` outline, `.` fill.
const ARROW: [&str; 17] = [
  "#",
  "##",
  "#.#",
  "#..#",
  "#...#",
  "#....#",
  "#.....#",
  "#......#",
  "#.......#",
  "#........#",
  "#.....#####",
  "#..#..#",
  "#.# #..#",
  "##  #..#",
  "#    #..#",
  "     #..#",
  "      ##",
];

fn put(image: &mut RgbaImage, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
  if x < 0 || y < 0 || x >= image.width() as i32 || y >= image.height() as i32 {
    return;
  }
  let px = image.get_pixel_mut(x as u32, y as u32);
  for (old, new) in px.0.iter_mut().zip(rgb) {
    let v = *old as f32 * (1.0 - alpha) + new as f32 * alpha;
    *old = v.round() as u8;
  }
}

/// Paints the pointer with its tip at `at`, a little larger than life.
fn pointer(image: &mut RgbaImage, at: Vec2) {
  let scale = 1.25_f32;
  let (x0, y0) = (at.x.round() as i32, at.y.round() as i32);
  let rows = ARROW.len() as f32;
  for py in 0..(rows * scale).ceil() as i32 {
    for px in 0..(12.0 * scale).ceil() as i32 {
      let row = ARROW[((py as f32 / scale) as usize).min(ARROW.len() - 1)];
      let col = (px as f32 / scale) as usize;
      let rgb = match row.as_bytes().get(col) {
        Some(b'#') => [16, 16, 16],
        Some(b'.') => [250, 250, 245],
        _ => continue,
      };
      put(image, x0 + px, y0 + py, rgb, 1.0);
    }
  }
}

/// A ring that grows and fades where a click happened; `f` runs from 0
/// to 1.
fn ring(image: &mut RgbaImage, at: Vec2, f: f32) {
  let r = 6.0 + 16.0 * f;
  let alpha = 0.85 * (1.0 - f);
  let p = view::pal();
  let c = p.lavender;
  let rgb = [c.0, c.1, c.2].map(|v| (to_srgb(v) * 255.0).round() as u8);
  let reach = r as i32 + 3;
  for dy in -reach..=reach {
    for dx in -reach..=reach {
      let d = ((dx * dx + dy * dy) as f32).sqrt();
      // A soft line about 2.5 px wide.
      let cover = (1.25 - (d - r).abs()).clamp(0.0, 1.0);
      if cover > 0.0 {
        let (x, y) = (at.x as i32 + dx, at.y as i32 + dy);
        put(image, x, y, rgb, alpha * cover);
      }
    }
  }
}

/// A linear colour channel in sRGB.
fn to_srgb(v: f32) -> f32 {
  if v <= 0.003_130_8 {
    v * 12.92
  } else {
    1.055 * v.powf(1.0 / 2.4) - 0.055
  }
}
