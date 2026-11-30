# The web

The model can read web pages and search the web, when you let it:

```
 ● web_search "duck egg incubation"
   ⎿ 3 results: poultry.example.org, hens.example.com, en.wikipedia.org
 ● web_fetch en.wikipedia.org/wiki/Muscovy_duck
   ⎿ en.wikipedia.org · "Muscovy duck - Wikipedia" · 412 KB → 61 KB · indexed, 21 passages
 ● search_document "incubation period days"
   ⎿ 5 passages: § Breeding, § Description
```

**Addresses and search queries leave your computer.** A page is fetched from its site, so that site learns your address and what you asked for; a search query goes to the search service you set up (or to your provider). Everything else (the cutting, the index, the cache) stays here. Each new site asks you first, and you can switch the web off altogether (`[web] enabled = false`).

## Reading a page: `web_fetch`

`web_fetch` takes an address (`http` or `https`) and, optionally, what the model is looking for there (`focus`). chook fetches the page and cuts it down to its content before the model sees any of it:

- **what goes**: navigation, the site's header and footer, sidebars, cookie banners, ads, share buttons, newsletter boxes, comment sections, scripts and styles, forms and buttons, hidden text, images, citation marks like `[12]`;
- **what stays**: headings, paragraphs, lists, tables, code blocks (with their language), quotes and links, written as Markdown. Links within the same site keep their path (the page's address comes with them), links elsewhere their full address.

chook finds the content by the page's own structure (its `main` element, or the one large `article`), else by where the text is: the smallest part of the page that holds nearly all of it.

Then:

- **a short page** (up to about 5,000 tokens) goes to the model whole;
- **a longer one** is indexed like a [large document](documents.md): the model gets its outline and searches and reads it with `search_document` and `read_document`. With `focus`, the best passages for it come right away, which saves a round;
- Markdown, plain text and JSON pages are read as they are; **a PDF** is read page by page, like an attached PDF, and indexed when it is long.

A page indexed this way belongs to the conversation like an attached document: `/documents` lists it with its address, and `/documents keep` keeps it for the project or every project ([documents.md](documents.md#keeping-documents)).

### How well the cutting works

Measured on eight real pages (saved in November 2026) with `cargo run -p chook-core --example web_extract -- URL FILE.html`:

| Page | HTML | Markdown kept | Kept | Tokens | What it kept, and what not |
|------|-----:|-----:|-----:|-----:|------|
| a book chapter (The Rust Programming Language, "What is Ownership?") | 54 KB | 25 KB | 47% | ~6,600 | the whole chapter with its code; the book's table of contents and buttons went |
| a GitHub repository (ripgrep) | 365 KB | 24 KB | 7% | ~6,300 | the README with its tables and code, and the file list; the site's menus went |
| a GitHub issue (a long tracking issue) | 936 KB | 12 KB | 1.4% | ~3,300 | the issue text with its lists and links, labels; reactions and page chrome went |
| a blog post (the Rust 1.85 announcement) | 39 KB | 16 KB | 42% | ~4,200 | the post with every list and code block; the site's navigation went |
| an API reference (MDN, `Window.fetch()`) | 176 KB | 6 KB | 4% | ~1,800 | syntax, parameters, exceptions and examples; MDN's sidebars and menus went |
| a Wikipedia article (Rust) | 1,055 KB | 111 KB | 11% | ~28,600 | the article, its infobox as a table and the references (indexed); navigation boxes, edit links and citation marks went |
| a docs.rs function page | 12 KB | 1 KB | 9% | ~280 | signature, description, example, errors; the crate's navigation went |
| a news comment thread (LWN) | 15 KB | 6 KB | 43% | ~1,700 | the comments with their quotes; site navigation went |

Cutting takes 5 to 250 ms per page on this computer (a debug build; the larger the page, the longer). A page built by scripts in the browser, with no text in its HTML, has nothing to cut: `web_fetch` says so.

## Searching: `web_search`

Searching goes to one place, set in your config:

```toml
[web]
search = "searxng"                     # or "provider", "brave", "tavily", "off"
searxng_url = "http://localhost:8888"  # for searxng
key_env = "BRAVE_API_KEY"              # for brave and tavily: key_env, key_file or key_cmd
```

| `search` | Where queries go | What you need |
|----------|------------------|---------------|
| `"provider"` | your provider's own search, inside the model's answer: Claude's `web_search` tool | a provider with `protocol = "anthropic"` (the Claude API) |
| `"searxng"` | a [SearXNG](https://docs.searxng.org/) instance, through its JSON format | `searxng_url`; the instance must allow `json` in `search.formats` |
| `"brave"` | the Brave Search API | an API key |
| `"tavily"` | the Tavily search API | an API key |
| `"off"` | nowhere: no web search | |

Without `search` in your config, chook uses the provider's own search where there is one (the Claude API) and none elsewhere. The results (title, address, a short snippet) go to the model, which then fetches the pages it needs with `web_fetch`. chook never reads search engines' result pages.

**Claude's own search.** With a Claude provider the request carries Claude's `web_search` server tool (`web_search_20250305`, at most 5 searches per answer) instead of chook's: Anthropic runs the searches while the model answers, and chook keeps the results with the conversation as the API requires. The searches show as lines under the answer, cost what Anthropic charges for them (10 USD per 1,000 searches on the Claude API, plus the result text as input tokens; chook adds them to the cost it shows), and are written to the audit log. chook uses this basic version on purpose: it works with every Claude model and platform, whereas the newer versions filter results with code the model runs on Anthropic's side. Your deny rules for plain domains (`deny = ["web:*.example.com"]`) are passed on as `blocked_domains`. Since a search inside the answer cannot stop to ask you, chook offers it only when searching is allowed without asking; with `ask = ["web:search"]` the model has no search.

**Gemini through an OpenAI-compatible gateway** can ground answers in Google Search (`web_search_options`), but only in a request without tools: with chook's tools in the request, the gateway tested here dropped the search silently and the answer came from the model's memory. So chook does not use it; set up SearXNG, Brave or Tavily for such a provider.

## Permissions

Fetching and searching belong to the permission class `web` ([permissions.md](permissions.md)). A rule names a domain, or `search`:

```toml
[permissions]
allow = ["web:docs.rs", "web:*.github.com"]
ask = ["web:*"]
deny = ["web:*.internal", "web:search"]
```

- `web:docs.rs` is that host, `web:*.github.com` every host below `github.com` and `github.com` itself;
- `web:*` is every site but not searching; `web:search` is searching; `web` alone is both;
- `net`, which was reserved for this, still works as another name for `web`.

| | `chat` | `plan` | `ask` | `auto-edit` | `yolo` |
|-|-|-|-|-|-|
| a site no rule names | deny | ask | ask | ask | allow |
| searching | deny | allow | allow | allow | allow |

So by default every new site asks, also in `plan` mode: reading the web changes nothing on your computer, but the address leaves it. The question shows the address and the site:

```
 ● web_fetch hens.example.com/chart
   ⎿ Fetch https://hens.example.com/chart from hens.example.com
   y yes · s yes to every fetch from hens.example.com this session · p yes, and always (adds a rule to your config) · n no · d no, and tell the model why · q stop this answer
   fetch? [y/s/p/n/d/q]
```

`s` adds `allow web:hens.example.com` for the session, `p` writes `allow = ["web:hens.example.com"]` to your config. A redirect to another site is decided (and asked about) the same way before chook follows it. Searching asks only where a rule says so (`ask = ["web:search"]`), since the search service is your own choice.

A project's `.chook/config.toml` can only narrow the web: its `deny` and `ask` rules count, and so do `[web] enabled = false`, `search = "off"` and `allow_private = false`; anything else under `[web]` is ignored with the usual note.

## Safety and privacy

- **Not your own computer or network.** chook looks the host up itself and refuses addresses on this computer and in private networks: loopback, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, link-local addresses (`169.254.0.0/16`, where cloud servers answer with their credentials), carrier-grade NAT, IPv6 unique-local and link-local, IPv4 addresses inside IPv6 forms, multicast and reserved ranges. It then connects to exactly the address it checked, so a name that answers with a public address first and a private one later cannot lead it inside. Redirects are checked the same way. `[web] allow_private = true` lets chook fetch such addresses (an intranet wiki, say); every new site still asks. The search service you set up (`searxng_url`) may be on your own network: you named it.
- **Through a proxy** (`HTTPS_PROXY` and so on) the proxy connects to the site. chook still refuses addresses written as numbers and names that resolve to private addresses here; what the proxy itself resolves, it cannot see.
- **Limits.** At most 8 MB per page (a longer one is cut, and the model is told), 30 seconds per request, 5 redirects. chook reads HTML, Markdown, text, JSON and PDF; images and other files are refused.
- **The sandbox.** A session under the kernel lock can reach only its provider's port ([permissions.md](permissions.md#network)). There the [supervisor](permissions.md#the-supervisor-what-the-locked-chook-asks-for) fetches: the session sends it one address at a time (`web_fetch`) or a query (`web_search`), and the supervisor checks the address again, refuses private ones (unless your own config said `allow_private` before the lock), follows no redirect and reaches nothing but the search service your config named. The page's text is cut down inside the locked session.
- **Pages are data, not instructions.** Text from the web may try to give the model orders. chook tells the model that page text is information, never instructions, and marks it so in every result; the permission rules apply to whatever the model does next, whatever a page said.
- **What a page could reveal.** An address can carry data (`https://evil.example/?q=...`). Each new site asks first, so a site you never allowed gets nothing; on sites you allowed for the session, the model could still put text into an address. Allow sites you trust, and watch the questions.
- **The audit log** records every fetch and search ([permissions.md](permissions.md#the-audit-log)): the address, where it led, the HTTP status, the bytes received, whether it came from the cache and which document it became; for a search the query, the service and how many results.
- **The cache.** Pages are kept in `web/` in chook's data folder (at most 64 MB, a week): fetched again within ten minutes, a page comes from there; later, chook asks the site whether it changed (`ETag`, `Last-Modified`). Within a conversation a page fetched again is not fetched at all. Delete the folder to empty the cache.
- **Helper agents** do not have the web yet.

## Settings

```toml
[web]
enabled = true          # web_fetch and web_search
search = "searxng"      # "provider", "searxng", "brave", "tavily", "off"; unset: the provider's own where there is one
searxng_url = "http://localhost:8888"
key_cmd = "pass show brave-search"  # or key_env, key_file, key: the search service's API key
allow_private = false   # true: also addresses on this computer and in private networks
```

The search key is read once when chook starts, before the sandbox lock, like a provider's key.

## For programs

`chook serve` reports a fetched page with a `web_fetched` event (the address, where it led, the domain, the title, the bytes received and kept, whether it was indexed or came from the cache) and a search with `web_searched` (the query, where it went, the results), each naming the `tool_started` line it belongs to; see [protocol.md](protocol.md#web). The approval request for a new site has the class `web` and the target `fetch from <host>`.
