//! What the real terminal sends, cut into pieces: keys, mouse reports,
//! pastes and answers to questions. The full screen acts on some of them
//! (its own keys, the mouse over its parts) and hands everything else to
//! the chat byte for byte, so the chat reads keys exactly as it would
//! from the terminal itself, in whatever encoding the terminal uses
//! (including the kitty keyboard protocol).

/// A key with its modifiers, as far as the full screen needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
  Char(char),
  Enter,
  Esc,
  Tab,
  BackTab,
  Backspace,
  Up,
  Down,
  Left,
  Right,
  Home,
  End,
  PageUp,
  PageDown,
  Insert,
  Delete,
  F(u8),
}

pub const SHIFT: u8 = 1;
pub const ALT: u8 = 2;
pub const CTRL: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
  pub code: Code,
  pub mods: u8,
}

impl Key {
  pub fn new(code: Code, mods: u8) -> Key {
    Key { code, mods }
  }

  pub fn plain(code: Code) -> Key {
    Key { code, mods: 0 }
  }

  /// A character typed without Ctrl or Alt.
  pub fn text(&self) -> Option<char> {
    match self.code {
      Code::Char(c) if self.mods & (CTRL | ALT) == 0 => Some(c),
      _ => None,
    }
  }
}

/// What a mouse report says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
  Press(u8),
  Release(u8),
  /// Motion with a button held (`Some`) or none.
  Drag(u8),
  Move,
  WheelUp,
  WheelDown,
  WheelLeft,
  WheelRight,
}

pub const BUTTON_LEFT: u8 = 0;
#[cfg(test)]
pub const BUTTON_RIGHT: u8 = 2;

/// A mouse report in the SGR encoding (`ESC [ < b ; x ; y M|m`), with
/// 0-based cell coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mouse {
  pub kind: MouseKind,
  pub x: usize,
  pub y: usize,
  pub mods: u8,
}

impl Mouse {
  /// The report for a program at (`x`, `y`) of its own screen (1-based
  /// there), in the SGR encoding.
  pub fn encode(&self, x: usize, y: usize) -> Vec<u8> {
    let (mut b, release) = match self.kind {
      MouseKind::Press(b) => (u32::from(b), false),
      MouseKind::Release(b) => (u32::from(b), true),
      MouseKind::Drag(b) => (u32::from(b) + 32, false),
      MouseKind::Move => (35, false),
      MouseKind::WheelUp => (64, false),
      MouseKind::WheelDown => (65, false),
      MouseKind::WheelLeft => (66, false),
      MouseKind::WheelRight => (67, false),
    };
    if self.mods & SHIFT != 0 {
      b += 4;
    }
    if self.mods & ALT != 0 {
      b += 8;
    }
    if self.mods & CTRL != 0 {
      b += 16;
    }
    let end = if release { 'm' } else { 'M' };
    format!("\x1b[<{b};{};{}{end}", x + 1, y + 1).into_bytes()
  }
}

/// One piece of input, with its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
  Key(Key, Vec<u8>),
  Mouse(Mouse),
  /// A bracketed paste: the text between the markers.
  Paste(Vec<u8>),
  /// Anything else (an answer to a question, a focus report, a key the
  /// full screen does not know): passed on as it is.
  Other(Vec<u8>),
}

/// Cuts the input into tokens; an incomplete sequence at the end of a
/// read waits for the next one (or for [`Tokenizer::flush`]).
#[derive(Debug, Default)]
pub struct Tokenizer {
  buf: Vec<u8>,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

impl Tokenizer {
  pub fn feed(&mut self, bytes: &[u8]) -> Vec<Token> {
    self.buf.extend_from_slice(bytes);
    let mut out = Vec::new();
    let mut i = 0;
    while i < self.buf.len() {
      match next(&self.buf[i..]) {
        Some((token, used)) => {
          out.push(token);
          i += used;
        }
        None => break,
      }
    }
    self.buf.drain(..i);
    out
  }

  /// True while part of a sequence waits for the rest.
  pub fn pending(&self) -> bool {
    !self.buf.is_empty()
  }

  /// Gives up waiting: a lone Escape is the Escape key, a cut sequence
  /// is passed on as it is.
  pub fn flush(&mut self) -> Vec<Token> {
    let rest = std::mem::take(&mut self.buf);
    if rest.is_empty() {
      return Vec::new();
    }
    if rest == b"\x1b" {
      return vec![Token::Key(Key::plain(Code::Esc), rest)];
    }
    if rest.len() == 2 && rest[0] == 0x1b && rest[1] != b'[' {
      // Alt with a key, cut off by the read.
      if let Some((t, _)) = next(&rest) {
        return vec![t];
      }
    }
    if rest.starts_with(PASTE_START) {
      return vec![Token::Paste(rest[PASTE_START.len()..].to_vec())];
    }
    vec![Token::Other(rest)]
  }
}

/// The first token of `b`, and how many bytes it took; None when `b`
/// ends in the middle of one.
fn next(b: &[u8]) -> Option<(Token, usize)> {
  let first = b[0];
  if first != 0x1b {
    return text_or_control(b);
  }
  if b.len() == 1 {
    return None;
  }
  match b[1] {
    b'[' => csi(b),
    b'O' => {
      if b.len() < 3 {
        return None;
      }
      let code = match b[2] {
        b'A' => Some(Code::Up),
        b'B' => Some(Code::Down),
        b'C' => Some(Code::Right),
        b'D' => Some(Code::Left),
        b'H' => Some(Code::Home),
        b'F' => Some(Code::End),
        b'M' => Some(Code::Enter),
        b'P' => Some(Code::F(1)),
        b'Q' => Some(Code::F(2)),
        b'R' => Some(Code::F(3)),
        b'S' => Some(Code::F(4)),
        _ => None,
      };
      let raw = b[..3].to_vec();
      Some(match code {
        Some(c) => (Token::Key(Key::plain(c), raw), 3),
        None => (Token::Other(raw), 3),
      })
    }
    b']' | b'P' | b'_' | b'^' => string(b),
    0x1b => {
      // ESC ESC: Alt+Escape, or Escape followed by a sequence. Taken as
      // the Escape key; the rest is read again.
      Some((Token::Key(Key::plain(Code::Esc), vec![0x1b]), 1))
    }
    _ => {
      // Alt with a key.
      let (token, used) = text_or_control(&b[1..])?;
      let mut raw = vec![0x1b];
      raw.extend_from_slice(&b[1..1 + used]);
      Some(match token {
        Token::Key(mut k, _) => {
          k.mods |= ALT;
          (Token::Key(k, raw), used + 1)
        }
        _ => (Token::Other(raw), used + 1),
      })
    }
  }
}

fn text_or_control(b: &[u8]) -> Option<(Token, usize)> {
  let first = b[0];
  let key = |code, mods| Key::new(code, mods);
  let k = match first {
    0x0d => key(Code::Enter, 0),
    0x0a => key(Code::Char('j'), CTRL),
    0x09 => key(Code::Tab, 0),
    0x7f | 0x08 => key(Code::Backspace, 0),
    0x1b => key(Code::Esc, 0),
    0x00 => key(Code::Char(' '), CTRL),
    0x01..=0x1a => key(Code::Char((b'a' + first - 1) as char), CTRL),
    0x1c..=0x1f => key(Code::Char((b'4' + first - 0x1c) as char), CTRL),
    _ => {
      let need = match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return Some((Token::Other(vec![first]), 1)),
      };
      if b.len() < need {
        return None;
      }
      let raw = b[..need].to_vec();
      return Some(match std::str::from_utf8(&raw) {
        Ok(s) => {
          let c = s.chars().next().expect("one character");
          (Token::Key(Key::plain(Code::Char(c)), raw), need)
        }
        Err(_) => (Token::Other(raw), need),
      });
    }
  };
  Some((Token::Key(k, vec![first]), 1))
}

/// OSC, DCS, APC, PM: up to BEL or the string terminator.
fn string(b: &[u8]) -> Option<(Token, usize)> {
  let mut i = 2;
  while i < b.len() {
    if b[i] == 0x07 {
      return Some((Token::Other(b[..=i].to_vec()), i + 1));
    }
    if b[i] == 0x1b {
      if i + 1 >= b.len() {
        return None;
      }
      if b[i + 1] == b'\\' {
        return Some((Token::Other(b[..i + 2].to_vec()), i + 2));
      }
    }
    i += 1;
  }
  None
}

fn csi(b: &[u8]) -> Option<(Token, usize)> {
  if b.starts_with(PASTE_START) {
    let body = &b[PASTE_START.len()..];
    let end = body.windows(PASTE_END.len()).position(|w| w == PASTE_END)?;
    let used = PASTE_START.len() + end + PASTE_END.len();
    return Some((Token::Paste(body[..end].to_vec()), used));
  }
  // The old X10 mouse encoding: three raw bytes after `ESC [ M`.
  if b.len() >= 3 && b[2] == b'M' {
    if b.len() < 6 {
      return None;
    }
    let raw = b[..6].to_vec();
    return Some((Token::Other(raw), 6));
  }
  let mut i = 2;
  while i < b.len() {
    let c = b[i];
    if (0x40..=0x7e).contains(&c) {
      let raw = b[..=i].to_vec();
      let body = &b[2..i];
      let token = decode_csi(body, c, &raw);
      return Some((token, i + 1));
    }
    if !(0x20..=0x3f).contains(&c) {
      // Not a sequence after all: pass on what came so far.
      return Some((Token::Other(b[..i].to_vec()), i));
    }
    i += 1;
  }
  None
}

fn params(body: &[u8]) -> Vec<Vec<u32>> {
  body
    .split(|&c| c == b';')
    .map(|group| {
      group
        .split(|&c| c == b':')
        .map(|p| {
          p.iter()
            .filter(|d| d.is_ascii_digit())
            .fold(0u32, |v, d| v.saturating_mul(10) + u32::from(d - b'0'))
        })
        .collect()
    })
    .collect()
}

/// The modifiers of an xterm modifier parameter (1 + bits).
fn mods_of(p: u32) -> u8 {
  let bits = p.saturating_sub(1);
  let mut m = 0;
  if bits & 1 != 0 {
    m |= SHIFT;
  }
  if bits & 2 != 0 {
    m |= ALT;
  }
  if bits & 4 != 0 {
    m |= CTRL;
  }
  m
}

fn decode_csi(body: &[u8], fin: u8, raw: &[u8]) -> Token {
  let other = || Token::Other(raw.to_vec());
  if body.first() == Some(&b'<') && (fin == b'M' || fin == b'm') {
    return match sgr_mouse(&body[1..], fin == b'm') {
      Some(m) => Token::Mouse(m),
      None => other(),
    };
  }
  if body.first().is_some_and(|c| b"<=>?".contains(c)) {
    // Answers to questions (`?62c`, `?1u`).
    return other();
  }
  let p = params(body);
  let first = |d: u32| p.first().and_then(|v| v.first()).copied().unwrap_or(d);
  let modp = p.get(1).and_then(|v| v.first()).copied().unwrap_or(1);
  let key = |code| Token::Key(Key::new(code, mods_of(modp)), raw.to_vec());
  match fin {
    b'A' => key(Code::Up),
    b'B' => key(Code::Down),
    b'C' => key(Code::Right),
    b'D' => key(Code::Left),
    b'H' => key(Code::Home),
    b'F' => key(Code::End),
    b'Z' => Token::Key(Key::new(Code::BackTab, SHIFT), raw.to_vec()),
    b'P' => key(Code::F(1)),
    b'Q' => key(Code::F(2)),
    b'S' => key(Code::F(4)),
    b'~' => {
      let code = match first(0) {
        1 | 7 => Code::Home,
        2 => Code::Insert,
        3 => Code::Delete,
        4 | 8 => Code::End,
        5 => Code::PageUp,
        6 => Code::PageDown,
        11..=15 => Code::F((first(0) - 10) as u8),
        17..=21 => Code::F((first(0) - 11) as u8),
        23 | 24 => Code::F((first(0) - 12) as u8),
        _ => return other(),
      };
      key(code)
    }
    b'u' => {
      // The kitty keyboard protocol: `ESC [ code ; mods u`.
      let code = match first(0) {
        13 => Code::Enter,
        27 => Code::Esc,
        9 => Code::Tab,
        127 | 8 => Code::Backspace,
        c => match char::from_u32(c) {
          Some(ch) if !ch.is_control() => Code::Char(ch),
          _ => return other(),
        },
      };
      let mut mods = mods_of(modp);
      let code = match code {
        Code::Tab if mods & SHIFT != 0 => Code::BackTab,
        // Shift with a letter is the capital letter, as the terminal
        // sends it without the protocol (`M` merges in the tabs).
        Code::Char(c) if mods & SHIFT != 0 && c.is_ascii_lowercase() => {
          mods &= !SHIFT;
          Code::Char(c.to_ascii_uppercase())
        }
        c => c,
      };
      Token::Key(Key::new(code, mods), raw.to_vec())
    }
    _ => other(),
  }
}

fn sgr_mouse(body: &[u8], release: bool) -> Option<Mouse> {
  let p = params(body);
  if p.len() < 3 {
    return None;
  }
  let b = *p[0].first()?;
  let x = (*p[1].first()?).max(1) as usize - 1;
  let y = (*p[2].first()?).max(1) as usize - 1;
  let mut mods = 0;
  if b & 4 != 0 {
    mods |= SHIFT;
  }
  if b & 8 != 0 {
    mods |= ALT;
  }
  if b & 16 != 0 {
    mods |= CTRL;
  }
  let button = (b & 3) as u8;
  let kind = if b & 64 != 0 {
    match b & 3 {
      0 => MouseKind::WheelUp,
      1 => MouseKind::WheelDown,
      2 => MouseKind::WheelLeft,
      _ => MouseKind::WheelRight,
    }
  } else if b & 32 != 0 {
    if button == 3 {
      MouseKind::Move
    } else {
      MouseKind::Drag(button)
    }
  } else if release {
    MouseKind::Release(button)
  } else {
    MouseKind::Press(button)
  };
  Some(Mouse { kind, x, y, mods })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn keys(input: &[u8]) -> Vec<Token> {
    Tokenizer::default().feed(input)
  }

  fn key(t: &Token) -> Key {
    match t {
      Token::Key(k, _) => *k,
      other => panic!("not a key: {other:?}"),
    }
  }

  #[test]
  fn sgr_mouse_reports_are_parsed() {
    let t = keys(b"\x1b[<0;10;5M\x1b[<0;10;5m\x1b[<32;11;5M\x1b[<65;1;1M");
    let m: Vec<Mouse> = t
      .iter()
      .map(|t| match t {
        Token::Mouse(m) => *m,
        other => panic!("{other:?}"),
      })
      .collect();
    assert_eq!(m[0].kind, MouseKind::Press(BUTTON_LEFT));
    assert_eq!((m[0].x, m[0].y), (9, 4));
    assert_eq!(m[1].kind, MouseKind::Release(BUTTON_LEFT));
    assert_eq!(m[2].kind, MouseKind::Drag(BUTTON_LEFT));
    assert_eq!(m[3].kind, MouseKind::WheelDown);
    assert_eq!((m[3].x, m[3].y), (0, 0));
    let t = keys(b"\x1b[<35;3;4M\x1b[<4;1;1M\x1b[<18;2;2M");
    let Token::Mouse(moved) = t[0] else { panic!() };
    assert_eq!(moved.kind, MouseKind::Move);
    let Token::Mouse(shifted) = t[1] else {
      panic!()
    };
    assert_eq!(shifted.mods, SHIFT);
    let Token::Mouse(right) = t[2] else { panic!() };
    assert_eq!(right.kind, MouseKind::Press(BUTTON_RIGHT));
    assert_eq!(right.mods, CTRL);
  }

  #[test]
  fn mouse_reports_are_encoded_again_for_the_chat() {
    let m = Mouse {
      kind: MouseKind::Press(BUTTON_LEFT),
      x: 40,
      y: 20,
      mods: 0,
    };
    assert_eq!(m.encode(3, 1), b"\x1b[<0;4;2M");
    let r = Mouse {
      kind: MouseKind::Release(BUTTON_LEFT),
      ..m
    };
    assert_eq!(r.encode(0, 0), b"\x1b[<0;1;1m");
    let w = Mouse {
      kind: MouseKind::WheelUp,
      mods: CTRL,
      ..m
    };
    assert_eq!(w.encode(0, 0), b"\x1b[<80;1;1M");
  }

  #[test]
  fn keys_in_their_encodings() {
    let t = keys(b"a\x14\x1b[5~\x1b[1;3D\x1bs\x1b[115;3u\x1b[116;5u\x7f");
    assert_eq!(key(&t[0]), Key::plain(Code::Char('a')));
    assert_eq!(key(&t[1]), Key::new(Code::Char('t'), CTRL));
    assert_eq!(key(&t[2]), Key::plain(Code::PageUp));
    assert_eq!(key(&t[3]), Key::new(Code::Left, ALT));
    assert_eq!(key(&t[4]), Key::new(Code::Char('s'), ALT));
    assert_eq!(key(&t[5]), Key::new(Code::Char('s'), ALT));
    assert_eq!(key(&t[6]), Key::new(Code::Char('t'), CTRL));
    assert_eq!(key(&t[7]), Key::plain(Code::Backspace));
    // Every token keeps its bytes, to be passed on unchanged.
    match &t[2] {
      Token::Key(_, raw) => assert_eq!(raw, b"\x1b[5~"),
      other => panic!("{other:?}"),
    }
  }

  #[test]
  fn utf8_and_cut_sequences_wait_for_the_rest() {
    let mut t = Tokenizer::default();
    assert!(t.feed(&"ü".as_bytes()[..1]).is_empty());
    let got = t.feed(&"ü".as_bytes()[1..]);
    assert_eq!(key(&got[0]), Key::plain(Code::Char('ü')));
    assert!(t.feed(b"\x1b[<0;1").is_empty());
    assert!(t.pending());
    let got = t.feed(b";1M");
    assert!(matches!(got[0], Token::Mouse(_)));
    // A lone Escape is the key once the wait is over.
    assert!(t.feed(b"\x1b").is_empty());
    let got = t.flush();
    assert_eq!(key(&got[0]), Key::plain(Code::Esc));
  }

  #[test]
  fn pastes_and_answers_are_whole_tokens() {
    let t = keys(
      b"\x1b[200~a\x1b[Ab\x1b[201~\x1b[?1u\x1b[?62;22c\x1b]11;rgb:0/0/0\x07",
    );
    assert_eq!(t[0], Token::Paste(b"a\x1b[Ab".to_vec()));
    assert_eq!(t[1], Token::Other(b"\x1b[?1u".to_vec()));
    assert_eq!(t[2], Token::Other(b"\x1b[?62;22c".to_vec()));
    assert_eq!(t[3], Token::Other(b"\x1b]11;rgb:0/0/0\x07".to_vec()));
  }

  #[test]
  fn enter_tab_and_function_keys() {
    let t = keys(b"\r\t\x1b[Z\x1bOP\x1b[15~\x1b[13u\x1b[9;2u");
    assert_eq!(key(&t[0]), Key::plain(Code::Enter));
    assert_eq!(key(&t[1]), Key::plain(Code::Tab));
    assert_eq!(key(&t[2]), Key::new(Code::BackTab, SHIFT));
    assert_eq!(key(&t[3]), Key::plain(Code::F(1)));
    assert_eq!(key(&t[4]), Key::plain(Code::F(5)));
    assert_eq!(key(&t[5]), Key::plain(Code::Enter));
    assert_eq!(key(&t[6]), Key::new(Code::BackTab, SHIFT));
  }

  #[test]
  fn the_full_screens_own_keys_in_their_encodings() {
    // Alt+3 (legacy and kitty), F3 (both), Ctrl+PgUp, Ctrl+PgDn,
    // Alt+Right, Alt+s, and Shift+m through the kitty protocol.
    let t = keys(
      b"\x1b3\x1b[51;3u\x1b[13~\x1bOR\x1b[5;5~\x1b[6;5~\x1b[1;3C\x1bs\
        \x1b[109;2u",
    );
    assert_eq!(key(&t[0]), Key::new(Code::Char('3'), ALT));
    assert_eq!(key(&t[1]), Key::new(Code::Char('3'), ALT));
    assert_eq!(key(&t[2]), Key::plain(Code::F(3)));
    assert_eq!(key(&t[3]), Key::plain(Code::F(3)));
    assert_eq!(key(&t[4]), Key::new(Code::PageUp, CTRL));
    assert_eq!(key(&t[5]), Key::new(Code::PageDown, CTRL));
    assert_eq!(key(&t[6]), Key::new(Code::Right, ALT));
    assert_eq!(key(&t[7]), Key::new(Code::Char('s'), ALT));
    assert_eq!(key(&t[8]), Key::plain(Code::Char('M')));
  }
}
