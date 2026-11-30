//! Cuts saved web pages down to their content and reports how much was
//! kept: `cargo run -p chook-core --example web_extract -- URL FILE.html
//! [OUT.md]`.

fn main() {
  let args: Vec<String> = std::env::args().skip(1).collect();
  let [url, file, rest @ ..] = args.as_slice() else {
    eprintln!("usage: web_extract URL FILE.html [OUT.md]");
    std::process::exit(2);
  };
  let html = std::fs::read(file).expect("the file");
  let text = String::from_utf8_lossy(&html);
  let url = reqwest::Url::parse(url).expect("a URL");
  let started = std::time::Instant::now();
  let page = chook_core::web::extract::html(&text, &url);
  let ms = started.elapsed().as_secs_f64() * 1000.0;
  println!(
    "{file}: {} KB of HTML -> {} KB of Markdown ({:.1}%), ~{} tokens, \
     {ms:.0} ms, title {:?}",
    html.len() / 1024,
    page.markdown.len() / 1024,
    100.0 * page.markdown.len() as f64 / html.len().max(1) as f64,
    page.markdown.len().div_ceil(4),
    page.title
  );
  if let Some(out) = rest.first() {
    std::fs::write(out, &page.markdown).expect("writing");
  }
}
