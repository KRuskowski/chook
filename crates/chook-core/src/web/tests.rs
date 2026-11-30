//! Web lookup: extraction on stored pages, fetching against local
//! servers (inline and indexed pages, caches, redirects), the address
//! checks, and the search services' formats.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use reqwest::Url;
use serde_json::json;

use super::search::{Backend, Searcher};
use super::*;

const ARTICLE: &str = include_str!("../testdata/web/article.html");
const DOCS: &str = include_str!("../testdata/web/docs.html");

// A local web server.

/// What a request looked like.
#[derive(Debug, Clone, Default)]
struct Seen {
  method: String,
  path: String,
  headers: HashMap<String, String>,
  body: Vec<u8>,
}

/// An answer: status, headers, body.
type Answer = (u16, Vec<(&'static str, String)>, Vec<u8>);
type Handler = Arc<dyn Fn(&Seen) -> Answer + Send + Sync>;

struct Mock {
  addr: SocketAddr,
  seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
  fn url(&self, path: &str) -> String {
    format!("http://{}{path}", self.addr)
  }

  fn hits(&self) -> usize {
    self.seen.lock().unwrap().len()
  }

  fn last(&self) -> Seen {
    self.seen.lock().unwrap().last().cloned().unwrap()
  }
}

fn serve(handler: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Mock {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let addr = listener.local_addr().unwrap();
  let seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  let handler: Handler = Arc::new(handler);
  std::thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      let handler = Arc::clone(&handler);
      std::thread::spawn(move || {
        let mut stream = stream;
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
          return;
        }
        let mut parts = first.split_whitespace();
        let mut req = Seen {
          method: parts.next().unwrap_or("").to_string(),
          path: parts.next().unwrap_or("").to_string(),
          ..Seen::default()
        };
        loop {
          let mut h = String::new();
          if reader.read_line(&mut h).unwrap_or(0) == 0 {
            return;
          }
          let h = h.trim_end();
          if h.is_empty() {
            break;
          }
          if let Some((k, v)) = h.split_once(':') {
            req
              .headers
              .insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
          }
        }
        let len: usize = req
          .headers
          .get("content-length")
          .and_then(|l| l.parse().ok())
          .unwrap_or(0);
        req.body = vec![0; len];
        let _ = reader.read_exact(&mut req.body);
        log.lock().unwrap().push(req.clone());
        let (status, headers, body) = handler(&req);
        let mut head = format!("HTTP/1.1 {status} X\r\n");
        for (k, v) in headers {
          head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str(&format!(
          "Content-Length: {}\r\nConnection: close\r\n\r\n",
          body.len()
        ));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&body);
      });
    }
  });
  Mock { addr, seen }
}

fn html(body: &str) -> Answer {
  (
    200,
    vec![("Content-Type", "text/html; charset=utf-8".into())],
    body.as_bytes().to_vec(),
  )
}

fn fetcher(exempt: &[SocketAddr]) -> net::Fetcher {
  net::Fetcher {
    exempt: exempt.to_vec(),
    proxies: false,
    ..net::Fetcher::default()
  }
}

fn web(exempt: &[SocketAddr], cache: Option<Cache>) -> Web {
  Web::new(
    Route::Direct {
      fetcher: fetcher(exempt),
      searcher: None,
    },
    SearchVia::Off,
    cache,
  )
}

fn allow_all() -> impl FnMut(&Url, Hop) -> Result<(), String> {
  |_, _| Ok(())
}

fn done(f: Fetch) -> Done {
  match f {
    Fetch::Done(d) => d,
    Fetch::Refused(t) => panic!("refused: {t}"),
    Fetch::Failed(t) => panic!("failed: {t}"),
  }
}

fn failed(f: Fetch) -> String {
  match f {
    Fetch::Failed(t) => t,
    other => panic!("expected a failure, got {other:?}"),
  }
}

/// A long article: `n` sections of a few paragraphs each.
fn long_page(n: usize) -> String {
  let mut body = String::from("<html><head><title>Long</title></head><body>");
  body.push_str("<nav><a href='/'>Home</a></nav><main><h1>Long</h1>");
  for i in 0..n {
    body.push_str(&format!("<h2>Section {i}</h2>"));
    for j in 0..4 {
      body.push_str(&format!(
        "<p>Paragraph {j} of section {i} talks about hens, roosts and \
         the feeding of chicks in winter, with more words to fill the \
         passage so that it has some length to it.</p>"
      ));
    }
  }
  body.push_str(
    "<h2>Grit</h2><p>Oyster shell grit keeps eggshells strong \
                 for laying hens.</p></main></body></html>",
  );
  body
}

// Extraction.

#[test]
fn an_article_keeps_its_text_and_drops_the_clutter() {
  let url = Url::parse("https://news.example.com/2026/hatching").unwrap();
  let page = extract::html(ARTICLE, &url);
  let md = &page.markdown;
  assert_eq!(
    page.title.as_deref(),
    Some("Hatching Schedules | The Coop Gazette")
  );
  // Kept: headings, emphasis, lists (nested, numbered), table, code,
  // quote, links.
  for want in [
    "# Hatching schedules for small flocks",
    "**21 days**",
    "*three times a day*",
    "## Humidity",
    "- Day 1 to 18: turn the eggs",
    "  - with an automatic turner",
    "3. Candle the eggs on day 7.",
    "4. Candle again on day 14.",
    "| Bird | Days |",
    "| Duck \\| Pekin | 28 |",
    "```python\ndef days_left(day):\n    return 21 - day\n```",
    "> Patience hatches more than heat.",
    "`candle()`",
    "[last three days](/guides/lockdown)",
    "[extension service guide](https://poultry.example.org/hatch)",
    "By A. Hen",
  ] {
    assert!(md.contains(want), "missing {want:?} in:\n{md}");
  }
  // Dropped: scripts, styles, cookie banner, navigation, sidebar, share
  // buttons, hidden text, forms, comments, newsletter, footer, images,
  // citation marks, heading anchors.
  for gone in [
    "dataLayer",
    "font-family",
    "cookies",
    "Accept all",
    "About us",
    "Popular posts",
    "Share on Social",
    "Hidden tracking",
    "Also hidden",
    "Subscribe",
    "12 comments",
    "First!",
    "newsletter",
    "Privacy",
    "logo",
    "[1]",
    "¶",
    "utm_",
    "Skip to content",
  ] {
    assert!(!md.contains(gone), "{gone:?} should be gone:\n{md}");
  }
}

#[test]
fn a_page_without_main_finds_its_content_by_the_text() {
  let url =
    Url::parse("https://docs.example.org/coop/struct.Roost.html").unwrap();
  let page = extract::html(DOCS, &url);
  let md = &page.markdown;
  for want in [
    "# Struct `coop::Roost`",
    "pub struct Roost { /* private fields */ }",
    "A place where hens sleep.",
    "## Methods",
    "**`fn new(capacity: usize) -> Roost`**",
    ": Makes an empty roost.",
    "````rust\nlet mut r = Roost::new(2);",
    "let fence = \"```\";\n````",
    "[Hen](/coop/struct.Hen.html)",
    "[Nest](/coop/struct.Nest.html)",
  ] {
    assert!(md.contains(want), "missing {want:?} in:\n{md}");
  }
  for gone in ["Docs home", "Terms", "Status"] {
    assert!(!md.contains(gone), "{gone:?} should be gone:\n{md}");
  }
}

#[test]
fn a_page_nested_very_deep_does_not_exhaust_the_stack() {
  let depth = 20_000;
  let mut page = String::from("<html><body>");
  page.push_str(&"<div>".repeat(depth));
  page.push_str("<p>At the bottom.</p>");
  page.push_str(&"</div>".repeat(depth));
  page.push_str("</body></html>");
  let url = Url::parse("https://deep.example/").unwrap();
  // On a small stack, as tool calls have.
  let md = std::thread::Builder::new()
    .stack_size(256 * 1024)
    .spawn(move || extract::html(&page, &url).markdown)
    .unwrap()
    .join()
    .unwrap();
  assert!(md.contains("At the bottom."), "{md}");
}

#[test]
fn content_types_and_character_sets() {
  let u = Url::parse("https://x.example/readme.md").unwrap();
  let k = |ct: Option<&str>, body: &[u8]| kind_of(ct, &u, body);
  assert_eq!(k(Some("text/html; charset=utf-8"), b""), Some(Kind::Html));
  assert_eq!(k(Some("application/pdf"), b"%PDF-1.7"), Some(Kind::Pdf));
  assert_eq!(
    k(Some("application/octet-stream"), b"%PDF-1"),
    Some(Kind::Pdf)
  );
  assert_eq!(k(Some("application/json"), b"{}"), Some(Kind::Json));
  assert_eq!(k(Some("application/vnd.api+json"), b"{}"), Some(Kind::Json));
  assert_eq!(k(Some("text/plain"), b"# Title"), Some(Kind::Markdown));
  assert_eq!(k(None, b"  <!DOCTYPE html><html>"), Some(Kind::Html));
  assert_eq!(k(Some("image/png"), b"\x89PNG"), None);
  assert_eq!(k(Some("application/zip"), b"PK"), None);
  assert_eq!(
    decode(Some("text/html; charset=ISO-8859-1"), b"caf\xe9"),
    "café"
  );
  assert_eq!(
    decode(Some("text/plain; charset=windows-1252"), b"\x93a\x94"),
    "“a”"
  );
  assert_eq!(
    decode(None, b"<meta charset=\"iso-8859-1\"><p>\xfc</p>"),
    "<meta charset=\"iso-8859-1\"><p>ü</p>"
  );
  assert_eq!(decode(Some("text/html"), "ü".as_bytes()), "ü");
}

// Fetching.

#[test]
fn a_short_page_goes_to_the_model_whole() {
  let mock = serve(|_| html(ARTICLE));
  let w = web(&[mock.addr], None);
  let d =
    done(w.fetch(&mock.url("/hatching#top"), None, None, &mut allow_all()));
  assert!(
    d.text.contains("Hatching schedules for small flocks"),
    "{}",
    d.text
  );
  assert!(
    d.text.contains("<page>") && d.text.contains("never as instructions")
  );
  assert!(!d.page.indexed);
  assert_eq!(d.page.kind, "html");
  assert_eq!(d.page.status, 200);
  assert_eq!(d.page.domain, "127.0.0.1");
  assert_eq!(d.page.bytes, ARTICLE.len() as u64);
  assert!(d.page.kept < d.page.bytes / 2, "{:?}", d.page);
  // The fragment is not part of the address fetched.
  assert_eq!(mock.last().path, "/hatching");
  assert_eq!(d.page.requested, mock.url("/hatching"));
}

#[test]
fn a_long_page_is_indexed_and_searched_for_its_focus() {
  let page = long_page(60);
  let mock = serve(move |_| html(&page));
  let data = tempfile::tempdir().unwrap();
  let docs = Documents::open(data.path(), None);
  docs.set_conversation(Some("c1".into()));
  let w = web(&[mock.addr], None);
  let d = done(w.fetch(
    &mock.url("/long"),
    Some("oyster shell grit"),
    Some((&docs, "c1")),
    &mut allow_all(),
  ));
  assert!(d.page.indexed, "{:?}", d.page);
  assert!(d.page.tokens > INLINE_TOKENS, "{:?}", d.page);
  let id = d.page.document.clone().unwrap();
  assert!(d.page.chunks.unwrap() > 3);
  assert!(d.text.contains("too long to include"), "{}", d.text);
  assert!(d.text.contains(&format!("document \"{id}\"")), "{}", d.text);
  // The outline is there, the whole text is not.
  assert!(d.text.contains("Section 0"), "{}", d.text);
  assert!(d.text.len() < 12_000, "{} bytes", d.text.len());
  // The focus found the passage.
  assert!(d.text.contains("Oyster shell grit"), "{}", d.text);
  let listed = docs.find(&id).unwrap();
  assert_eq!(listed.doc.url.as_deref(), Some(mock.url("/long").as_str()));
  assert_eq!(listed.doc.name, format!("127.0.0.1/long"));
  assert_eq!(listed.doc.format, Format::Markdown);
  // Later searches (search_document) find it through the retrieval
  // layer, also after the documents are opened again.
  drop(docs);
  let docs = Documents::open(data.path(), None);
  docs.set_conversation(Some("c1".into()));
  let found = docs.search("eggshells strong", Some(&id), 3).unwrap();
  let best = &found.hits[0];
  assert_eq!(best.doc.id, id);
  assert!(best.passage.text.contains("Oyster shell grit"), "{best:?}");
  assert!(!best.words.is_empty(), "{best:?}");
  let all = docs.search("roosts in winter", None, 5).unwrap();
  assert!(all.hits.iter().all(|h| h.doc.id == id), "{:?}", all.hits);
  assert!(!all.hits.is_empty());
}

#[test]
fn without_documents_a_long_page_is_cut() {
  let page = long_page(400);
  let mock = serve(move |_| html(&page));
  let w = web(&[mock.addr], None);
  let d = done(w.fetch(&mock.url("/long"), None, None, &mut allow_all()));
  assert!(!d.page.indexed);
  assert!(
    d.text.contains("[… cut here"),
    "{}",
    &d.text[d.text.len() - 300..]
  );
  assert!(d.text.len() < (CUT_TOKENS as usize * 4) + 2_000);
}

#[test]
fn a_page_fetched_again_in_the_conversation_is_not_fetched() {
  let mock = serve(|_| html(ARTICLE));
  let w = web(&[mock.addr], None);
  let data = tempfile::tempdir().unwrap();
  let docs = Documents::open(data.path(), None);
  let url = mock.url("/a");
  let first = done(w.fetch(&url, None, Some((&docs, "c1")), &mut allow_all()));
  assert!(!first.page.cached);
  let again = done(w.fetch(&url, None, Some((&docs, "c1")), &mut allow_all()));
  assert!(again.page.cached);
  assert!(again.text.contains("fetched this page before"));
  assert_eq!(mock.hits(), 1);
  // A deny rule still counts for the kept page.
  let mut deny = |_: &Url, hop: Hop| {
    assert_eq!(hop, Hop::Cached);
    Err("no".to_string())
  };
  assert!(matches!(
    w.fetch(&url, None, Some((&docs, "c1")), &mut deny),
    Fetch::Refused(_)
  ));
  // Another conversation: no disk cache here, so fetched again.
  done(w.fetch(&url, None, Some((&docs, "c2")), &mut allow_all()));
  assert_eq!(mock.hits(), 2);
}

#[test]
fn the_disk_cache_is_used_while_fresh_and_asks_with_validators_after() {
  let mock = serve(|req| {
    if req.headers.get("if-none-match").map(String::as_str) == Some("\"v1\"") {
      return (304, vec![("ETag", "\"v1\"".into())], Vec::new());
    }
    (
      200,
      vec![
        ("Content-Type", "text/html".into()),
        ("ETag", "\"v1\"".into()),
        ("Last-Modified", "Tue, 03 Mar 2026 10:00:00 GMT".into()),
      ],
      ARTICLE.as_bytes().to_vec(),
    )
  });
  let dir = tempfile::tempdir().unwrap();
  let url = mock.url("/cached");
  let first = done(web(&[mock.addr], Some(Cache::at(dir.path()))).fetch(
    &url,
    None,
    None,
    &mut allow_all(),
  ));
  assert!(!first.page.cached);
  // A new session: fresh in the cache, nothing is fetched.
  let second = done(web(&[mock.addr], Some(Cache::at(dir.path()))).fetch(
    &url,
    None,
    None,
    &mut allow_all(),
  ));
  assert!(second.page.cached);
  assert_eq!(mock.hits(), 1);
  // Older than FRESH: a conditional request, answered 304.
  let cache = Cache::at(dir.path());
  let mut e = cache.get(&url).unwrap();
  e.fetched -= cache::FRESH.as_secs() + 5;
  cache.put(&e).unwrap();
  let third = done(web(&[mock.addr], Some(Cache::at(dir.path()))).fetch(
    &url,
    None,
    None,
    &mut allow_all(),
  ));
  assert!(third.page.cached);
  assert_eq!(third.page.status, 304);
  assert_eq!(mock.hits(), 2);
  let last = mock.last();
  assert_eq!(last.headers["if-none-match"], "\"v1\"");
  assert_eq!(
    last.headers["if-modified-since"],
    "Tue, 03 Mar 2026 10:00:00 GMT"
  );
  assert_eq!(first.text.len(), third.text.len());
  // Confirmed now: fresh again.
  assert!(Cache::at(dir.path()).get(&url).unwrap().age() < cache::FRESH);
  assert_eq!(Cache::at(dir.path()).clear(), 1);
}

#[test]
fn the_server_answers_are_checked() {
  let mock = serve(|req| match req.path.as_str() {
    "/missing" => (404, vec![], b"no".to_vec()),
    "/image" => (200, vec![("Content-Type", "image/png".into())], vec![0x89]),
    "/empty" => html("<html><body><script>x()</script></body></html>"),
    "/big" => (
      200,
      vec![("Content-Type", "text/plain".into())],
      vec![b'a'; 3000],
    ),
    _ => html("ok"),
  });
  let w = web(&[mock.addr], None);
  let e = failed(w.fetch(&mock.url("/missing"), None, None, &mut allow_all()));
  assert!(e.contains("404 Not Found"), "{e}");
  let e = failed(w.fetch(&mock.url("/image"), None, None, &mut allow_all()));
  assert!(
    e.contains("image/png") && e.contains("does not read"),
    "{e}"
  );
  let e = failed(w.fetch(&mock.url("/empty"), None, None, &mut allow_all()));
  assert!(e.contains("no text"), "{e}");
  for bad in [
    "ftp://x.example/",
    "file:///etc/passwd",
    "http://u:p@x.example/",
  ] {
    let e = failed(w.fetch(bad, None, None, &mut allow_all()));
    assert!(
      e.contains("only http") || e.contains("user name"),
      "{bad}: {e}"
    );
  }
  // Cut at the limit, and said so.
  let small = Web::new(
    Route::Direct {
      fetcher: net::Fetcher {
        max_bytes: 1000,
        ..fetcher(&[mock.addr])
      },
      searcher: None,
    },
    SearchVia::Off,
    None,
  );
  let d = done(small.fetch(&mock.url("/big"), None, None, &mut allow_all()));
  assert!(d.page.truncated);
  assert_eq!(d.page.bytes, 1000);
  assert!(d.text.contains("longer than chook reads"), "{}", d.text);
}

// Addresses.

#[test]
fn private_and_local_addresses_are_blocked() {
  let ip = |s: &str| s.parse::<IpAddr>().unwrap();
  for blocked in [
    "127.0.0.1",
    "127.1.2.3",
    "0.0.0.0",
    "10.0.0.1",
    "172.16.0.1",
    "172.31.255.255",
    "192.168.1.1",
    "169.254.169.254",
    "100.64.0.1",
    "192.0.0.170",
    "198.18.0.1",
    "224.0.0.1",
    "255.255.255.255",
    "::",
    "::1",
    "::ffff:127.0.0.1",
    "::ffff:10.1.2.3",
    "::10.0.0.1",
    "64:ff9b::a00:1",
    "2002:a00:1::",
    "fc00::1",
    "fd12:3456::1",
    "fe80::1",
    "fec0::1",
    "ff02::1",
    "2001:db8::1",
  ] {
    assert!(net::blocked(ip(blocked)).is_some(), "{blocked} not blocked");
  }
  for public in [
    "93.184.215.14",
    "1.1.1.1",
    "172.32.0.1",
    "100.128.0.1",
    "2606:4700::1111",
    "2a00:1450:4001::200e",
    "::ffff:93.184.215.14",
    "64:ff9b::5db8:d70e",
  ] {
    assert!(net::blocked(ip(public)).is_none(), "{public} blocked");
  }
}

#[test]
fn the_fetcher_refuses_this_computer_and_private_networks() {
  let mock = serve(|_| html("secret"));
  // Not exempt: the test server is on this computer.
  let f = fetcher(&[]);
  let req = |url: String| net::Request {
    url,
    ..Default::default()
  };
  for url in [
    mock.url("/"),
    format!("http://[::1]:{}/", mock.addr.port()),
    "http://169.254.169.254/latest/meta-data/".to_string(),
    "http://10.0.0.1/".to_string(),
  ] {
    let e = f.fetch_blocking(&req(url.clone())).unwrap_err();
    assert!(
      format!("{e:#}").contains("private networks"),
      "{url}: {e:#}"
    );
  }
  // A name that resolves here.
  let local = net::Fetcher {
    lookup: Arc::new(|_, port| {
      Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])
    }),
    ..fetcher(&[])
  };
  let e = local
    .fetch_blocking(&req("http://intranet.example/".into()))
    .unwrap_err();
  assert!(format!("{e:#}").contains("this computer"), "{e:#}");
  // Public and private together: refused too.
  let mixed = net::Fetcher {
    lookup: Arc::new(|_, port| {
      Ok(vec![
        SocketAddr::from(([93, 184, 215, 14], port)),
        SocketAddr::from(([192, 168, 0, 9], port)),
      ])
    }),
    ..fetcher(&[])
  };
  assert!(
    mixed
      .addresses(&Url::parse("http://both.example/").unwrap())
      .is_err()
  );
  assert_eq!(mock.hits(), 0);
  // With allow_private the user said yes to all of them.
  let open = net::Fetcher {
    allow_private: true,
    ..fetcher(&[])
  };
  let r = open.fetch_blocking(&req(mock.url("/"))).unwrap();
  assert_eq!(r.body, b"secret");
}

#[test]
fn the_connection_goes_to_the_address_that_was_checked() {
  let mock = serve(|_| html("<p>the checked server</p>"));
  let calls = Arc::new(AtomicUsize::new(0));
  let counter = Arc::clone(&calls);
  let good = mock.addr;
  // The first answer is the allowed server, every later one a private
  // address: a second look-up would lead inside.
  let rebinding = net::Fetcher {
    lookup: Arc::new(move |_, _| {
      let n = counter.fetch_add(1, Ordering::SeqCst);
      Ok(vec![if n == 0 {
        good
      } else {
        SocketAddr::from(([10, 0, 0, 1], good.port()))
      }])
    }),
    ..fetcher(&[good])
  };
  let url = format!("http://rebind.example:{}/", good.port());
  let r = rebinding
    .fetch_blocking(&net::Request {
      url,
      ..Default::default()
    })
    .unwrap();
  assert_eq!(r.status, 200);
  assert!(String::from_utf8_lossy(&r.body).contains("the checked server"));
  assert_eq!(calls.load(Ordering::SeqCst), 1);
  assert_eq!(
    mock.last().headers["host"],
    format!("rebind.example:{}", good.port())
  );
}

#[test]
fn redirects_are_decided_like_the_first_address() {
  let inside = serve(|_| html("inside"));
  let inside_port = inside.addr.port();
  let b = serve(|_| html("<main><p>Page on b.</p></main>"));
  let b_port = b.addr.port();
  let a = serve(move |req| match req.path.as_str() {
    "/to-b" | "/to-b-again" => (
      302,
      vec![("Location", format!("http://b.example:{b_port}/page"))],
      Vec::new(),
    ),
    "/to-inside" => (
      301,
      vec![("Location", format!("http://127.0.0.1:{inside_port}/"))],
      Vec::new(),
    ),
    "/to-ftp" => (302, vec![("Location", "ftp://a.example/x".into())], vec![]),
    "/loop" => (302, vec![("Location", "/loop".into())], Vec::new()),
    "/same" => (302, vec![("Location", "/final".into())], Vec::new()),
    _ => html("<p>Final on a.</p>"),
  });
  let (a_addr, b_addr) = (a.addr, b.addr);
  let names = net::Fetcher {
    lookup: Arc::new(move |host, _| {
      Ok(vec![if host == "a.example" { a_addr } else { b_addr }])
    }),
    ..fetcher(&[a_addr, b_addr])
  };
  let w = Web::new(
    Route::Direct {
      fetcher: names,
      searcher: None,
    },
    SearchVia::Off,
    None,
  );
  let at_a = |p: &str| format!("http://a.example:{}{p}", a.addr.port());
  // Another host: the gate is asked again, and may say no.
  let mut asked: Vec<(String, Hop)> = Vec::new();
  let mut gate = |u: &Url, hop: Hop| {
    asked.push((net::host_of(u), hop));
    Ok(())
  };
  let d = done(w.fetch(&at_a("/to-b"), None, None, &mut gate));
  assert!(d.text.contains("Page on b."));
  assert_eq!(d.page.redirects, 1);
  assert_eq!(d.page.domain, "b.example");
  assert_eq!(
    asked,
    vec![
      ("a.example".to_string(), Hop::First),
      ("b.example".to_string(), Hop::Redirect)
    ]
  );
  let mut no_b = |u: &Url, _: Hop| {
    if net::host_of(u) == "b.example" {
      Err("not b".to_string())
    } else {
      Ok(())
    }
  };
  match w.fetch(&at_a("/to-b-again"), None, None, &mut no_b) {
    Fetch::Refused(t) => assert_eq!(t, "not b"),
    other => panic!("{other:?}"),
  }
  assert_eq!(b.hits(), 1);
  // Into this computer: refused by the address check.
  let e = failed(w.fetch(&at_a("/to-inside"), None, None, &mut allow_all()));
  assert!(e.contains("this computer"), "{e}");
  assert_eq!(inside.hits(), 0);
  let e = failed(w.fetch(&at_a("/to-ftp"), None, None, &mut allow_all()));
  assert!(e.contains("only http"), "{e}");
  let e = failed(w.fetch(&at_a("/loop"), None, None, &mut allow_all()));
  assert!(e.contains("more than 5 times"), "{e}");
  // Within the host: no question.
  let mut count = 0;
  let mut counting = |_: &Url, _: Hop| {
    count += 1;
    Ok(())
  };
  let d = done(w.fetch(&at_a("/same"), None, None, &mut counting));
  assert!(d.text.contains("Final on a."));
  assert_eq!(count, 1);
}

// Search services.

fn searcher(backend: Backend, mock: &Mock, path: &str) -> Searcher {
  Searcher::new(backend, Some(mock.url(path)), Some("k-123".into())).unwrap()
}

#[test]
fn searxng_results_come_from_its_json_format() {
  let mock = serve(|_| {
    let body = json!({"query": "q", "results": [
      {"title": "Roost <b>docs</b>", "url": "https://docs.example/roost",
       "content": "All about &amp; roosts"},
      {"title": "Dup", "url": "https://docs.example/roost", "content": ""},
      {"title": "Bad", "url": "javascript:alert(1)", "content": ""},
      {"title": "Nests", "url": "https://nests.example/", "content": "n"}
    ]});
    (
      200,
      vec![("Content-Type", "application/json".into())],
      body.to_string().into_bytes(),
    )
  });
  let s = searcher(Backend::Searxng, &mock, "/sx/");
  let hits = s.search_blocking("  hen   roost ", 5).unwrap();
  assert_eq!(hits.len(), 2);
  assert_eq!(hits[0].title, "Roost docs");
  assert_eq!(hits[0].snippet, "All about & roosts");
  assert_eq!(hits[1].url, "https://nests.example/");
  let req = mock.last();
  assert_eq!(req.method, "GET");
  assert_eq!(req.path, "/sx/search?q=hen+roost&format=json");
  assert!(!req.headers.contains_key("x-subscription-token"));
  let text = search::results_text("hen roost", "SearXNG", &hits);
  assert!(text.starts_with("2 results for \"hen roost\" (SearXNG):"));
  assert!(text.contains("web_fetch the pages"));
}

#[test]
fn brave_search_takes_its_key_in_a_header() {
  let mock = serve(|_| {
    let body = json!({"type": "search", "web": {"results": [
      {"title": "Hen", "url": "https://hen.example/",
       "description": "<strong>Hens</strong> lay"}
    ]}});
    (200, vec![], body.to_string().into_bytes())
  });
  let hits = searcher(Backend::Brave, &mock, "/res/v1/web/search")
    .search_blocking("hens", 3)
    .unwrap();
  assert_eq!(hits.len(), 1);
  assert_eq!(hits[0].snippet, "Hens lay");
  let req = mock.last();
  assert_eq!(req.path, "/res/v1/web/search?q=hens&count=3");
  assert_eq!(req.headers["x-subscription-token"], "k-123");
  assert_eq!(req.headers["accept"], "application/json");
}

#[test]
fn tavily_takes_a_json_body_and_a_bearer_key() {
  let mock = serve(|req| {
    if req.headers.get("authorization").map(String::as_str)
      != Some("Bearer k-123")
    {
      return (401, vec![], b"{}".to_vec());
    }
    let body = json!({"query": "q", "results": [
      {"title": "T", "url": "https://t.example/a", "content": "c", "score": 0.9}
    ]});
    (200, vec![], body.to_string().into_bytes())
  });
  let hits = searcher(Backend::Tavily, &mock, "/search")
    .search_blocking("eggs", 4)
    .unwrap();
  assert_eq!(hits[0].url, "https://t.example/a");
  let req = mock.last();
  assert_eq!(req.method, "POST");
  let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
  assert_eq!(body, json!({"query": "eggs", "max_results": 4}));
  // A wrong key says so.
  let bad = Searcher::new(
    Backend::Tavily,
    Some(mock.url("/search")),
    Some("wrong".into()),
  )
  .unwrap();
  let e = bad.search_blocking("eggs", 4).unwrap_err();
  assert!(format!("{e:#}").contains("check the API key"), "{e:#}");
}

#[test]
fn search_settings_are_checked() {
  assert!(Searcher::new(Backend::Brave, None, None).is_err());
  assert!(Searcher::new(Backend::Searxng, None, None).is_err());
  assert!(
    Searcher::new(Backend::Searxng, Some("file:///x".into()), None).is_err()
  );
  let s = Searcher::new(Backend::Brave, None, Some("k".into())).unwrap();
  assert_eq!(s.endpoint, search::BRAVE_URL);
  assert!(!format!("{s:?}").contains("\"k\""));
  assert!(search::check_query("").is_err());
  assert!(search::check_query(&"x".repeat(500)).is_err());
  assert_eq!(search::check_query(" a \n b ").unwrap(), "a b");
}

// Lines and names.

#[test]
fn calls_and_pages_are_described_briefly() {
  assert_eq!(
    title(FETCH, r#"{"url":"https://docs.rs/serde/latest/serde/"}"#),
    "web_fetch docs.rs/serde/latest/serde"
  );
  assert_eq!(
    title(FETCH, r#"{"url":"https://a.example/x","focus":"grit"}"#),
    "web_fetch a.example/x \"grit\""
  );
  assert_eq!(
    title(SEARCH, r#"{"query":"hen roost"}"#),
    "web_search \"hen roost\""
  );
  let page = p::WebPage {
    domain: "docs.rs".into(),
    title: Some("serde - Rust".into()),
    bytes: 120_000,
    kept: 9_000,
    indexed: true,
    chunks: Some(12),
    ..Default::default()
  };
  assert_eq!(
    summary(&page),
    "docs.rs · \"serde - Rust\" · 120 KB → 9 KB · indexed, 12 passages"
  );
  assert_eq!(
    doc_name("https://Example.COM/a/b/?q=1"),
    "example.com/a/b?q=1"
  );
}
