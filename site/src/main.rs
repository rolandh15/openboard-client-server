//! Renders the fork's landing page into `_out/`: one `index.html`, one `styles.css`,
//! one `main.js`, no dependencies and no build step on the output side.
//!
//! The page tells the fork's story — a local-first board that grows a server — in the
//! upstream's visual language (navy and cream, Bricolage Grotesque, grain) with its
//! own layout, and credits Igor Syrbu's OpenBoard in the hero, the credits section,
//! and the footer.

use std::fs;
use std::path::Path;

const UPSTREAM: &str = "https://github.com/igorsyrbu/openboard";
const FORK: &str = "https://github.com/rolandh15/openboard-client-server";
const UPSTREAM_SITE: &str = "https://igorsyrbu.github.io/openboard/";

fn main() {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("_out");
    fs::create_dir_all(&out).expect("create _out");
    fs::write(out.join("index.html"), index()).expect("index.html");
    fs::write(out.join("styles.css"), styles()).expect("styles.css");
    fs::write(out.join("main.js"), main_js()).expect("main.js");
    fs::write(out.join(".nojekyll"), "").expect(".nojekyll");
    println!("site built into {}", out.display());
}

fn index() -> String {
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>OpenBoard Client–Server — the board, with a server of its own</title>
<meta name="description" content="A fork of Igor Syrbu's OpenBoard: the local-first project manager grows a server. One authoritative board, clients that cache it, and offline that keeps working.">
<meta property="og:title" content="OpenBoard Client–Server">
<meta property="og:description" content="The local-first project manager grows a server: one authoritative board, cached clients, offline that keeps working. A fork of OpenBoard by Igor Syrbu.">
<meta property="og:type" content="website">
<meta property="og:url" content="{fork}/">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link href="https://fonts.googleapis.com/css2?family=Bricolage+Grotesque:opsz,wght@12..96,300..800&family=Instrument+Serif:ital@0;1&family=Inter:wght@400;500;600&family=JetBrains+Mono:wght@400;500&display=swap" rel="stylesheet">
<link rel="stylesheet" href="styles.css">
</head>
<body>

<header class="top">
  <a class="brand" href="#top">
    <svg class="mark" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="7" height="16" rx="1.5"/><rect x="14" y="4" width="7" height="9" rx="1.5"/><rect x="14" y="17" width="7" height="3" rx="1.5"/></svg>
    <span>OpenBoard <em>Client–Server</em></span>
  </a>
  <nav>
    <a href="#story">Story</a>
    <a href="#api">API</a>
    <a href="#sync">Sync</a>
    <a href="#credits">Credits</a>
    <a class="gh" href="{fork}" aria-label="GitHub">
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"/></svg>
    </a>
  </nav>
</header>

<main id="top">

<section class="hero">
  <p class="kicker">A fork of <a href="{upstream}">OpenBoard</a> by Igor Syrbu</p>
  <h1>The board grows<br><span class="serif">a server of its own.</span></h1>
  <p class="lede">OpenBoard is local-first: one SQLite file, three native apps, a CLI and an MCP
  server for agents. This fork adds the server half — one authoritative board over HTTP, clients
  that cache it locally, and offline that keeps working when the network doesn't.</p>
  <div class="cta">
    <a class="button" href="{fork}">View on GitHub</a>
    <a class="button ghost" href="{upstream_site}">The original site ↗</a>
  </div>
  <dl class="facts">
    <div><dt>Phase</dt><dd>2 of 5 shipped</dd></div>
    <div><dt>Core</dt><dd>~22.5k lines of Rust</dd></div>
    <div><dt>New deps</dt><dd>zero</dd></div>
    <div><dt>License</dt><dd>MIT, upstream and fork</dd></div>
  </dl>
</section>

<section class="story" id="story">
  <h2>Why a fork, and why this shape</h2>
  <div class="story-grid">
    <article>
      <h3>The stack was already there</h3>
      <p>OpenBoard ships a complete replication framework for its S3 connector: an append-only
      change feed written by every code path, hybrid logical clocks, per-field last-writer-wins
      <code>apply</code>, and discard. The connector shuttles those lines through a bucket by
      shelling out to the CLI. A server replaces the bucket with an HTTP endpoint — the lines,
      the clocks, and the conflict rules are inherited, not invented.</p>
    </article>
    <article>
      <h3>Cache, not proxy</h3>
      <p>Clients keep a full local <code>ProjectStore</code>. Apps, CLI, and MCP talk to it exactly
      as today — full in-process speed. Replication is a background concern: push your lines, pull
      everyone else's, apply them into the cache. The apps' existing once-a-second change poll
      notices and reloads. No app render logic changes.</p>
    </article>
    <article>
      <h3>The server writes nothing of its own</h3>
      <p>Authority comes from being the convergence point, not from veto power. The server applies
      client lines like any store does; conflicts resolve per field by logical clock, losers kept
      in history. A client offline for a week converges by applying what it missed — the same
      guarantee the S3 peers already have.</p>
    </article>
  </div>
</section>

<section class="api" id="api">
  <h2>One process, eight routes</h2>
  <p class="sub"><code>openboard serve</code> — headless, file-locked, hand-rolled HTTP/1.1 on
  <code>std::net</code>. The RPC route reuses the same dispatch table the Windows app calls through
  the C ABI; a remote client is just another caller of the store.</p>
  <div class="routes">
    <div class="route"><code>GET  /health</code><span>liveness, device id, data version — the only unauthenticated route</span></div>
    <div class="route"><code>POST /rpc</code><span>any store method: <code>{{"method": "create_project", "args": {{…}}}}</code></span></div>
    <div class="route"><code>GET  /changes</code><span>the change feed as NDJSON: <code>?since=&amp;limit=&amp;skip_device=&amp;connector=</code></span></div>
    <div class="route"><code>POST /apply</code><span>change lines applied in one transaction, per-field LWW</span></div>
    <div class="route"><code>GET  /snapshot</code><span>the whole board as the export JSON — bootstrap for a new client</span></div>
    <div class="route"><code>POST /snapshot</code><span>replace a store's contents from an export body</span></div>
    <div class="route"><code>GET  /attachments/&lt;key&gt;</code><span>attachment bytes by storage key</span></div>
    <div class="route"><code>PUT  /attachments/&lt;key&gt;</code><span>upload bytes; the row travels with the feed</span></div>
  </div>
  <div class="term" role="img" aria-label="Terminal example">
    <div class="term-bar"><i></i><i></i><i></i><span>openboard serve</span></div>
    <pre><code>$ openboard serve --bind 0.0.0.0:4242
openboard serving on http://0.0.0.0:4242
token: 9f2c…            <span class="dim"># server.token beside the store, or --token</span>

$ curl -X POST http://board.local:4242/rpc \
    -H "Authorization: Bearer $TOKEN" \
    -d '{{"method":"create_project","args":{{"name":"Launch"}}}}'
{{"ok":{{"key":"LAN","name":"Launch",…}}}}</code></pre>
  </div>
</section>

<section class="sync" id="sync">
  <h2>How a client stays current</h2>
  <ol class="steps">
    <li><span class="n">1</span><div><h3>Bootstrap</h3><p>A new client creates its cache and imports the server's snapshot — the whole board in one JSON document.</p></div></li>
    <li><span class="n">2</span><div><h3>Push</h3><p>Writes happen locally as always; the feed records them. The sync loop uploads the lines since its push cursor and advances it.</p></div></li>
    <li><span class="n">3</span><div><h3>Pull</h3><p><code>GET /changes?since=…&amp;skip_device=…</code> returns everyone else's lines; the client applies them and advances its pull cursor. Duplicates are idempotent.</p></div></li>
    <li><span class="n">4</span><div><h3>Converge</h3><p>The apps' one-second <code>data_version</code> poll notices the applied lines and reloads. Offline clients keep working and merge on return.</p></div></li>
  </ol>
  <div class="diagram" aria-hidden="true">
    <pre>
                 ┌────────────────────────────┐
                 │  server (openboard serve)  │
                 │  authoritative SQLite      │
                 └─────▲──────────────▲───────┘
              push/pull│              │push/pull
        ┌──────────────┴───┐    ┌─────┴──────────────┐
        │ client (cache)   │    │ client (cache)     │
        │ apps · CLI · MCP │    │ apps · CLI · MCP   │
        └──────────────────┘    └────────────────────┘</pre>
  </div>
</section>

<section class="roadmap" id="roadmap">
  <h2>The road</h2>
  <ul class="phases">
    <li class="done"><span>Phase 1</span><strong>Server</strong><p><code>openboard serve</code>, the HTTP API, token handling, tests.</p></li>
    <li class="done"><span>Phase 2</span><strong>Client sync</strong><p><code>connect</code> / <code>sync</code>, bootstrap, cursors, the push/pull loop.</p></li>
    <li><span>Phase 3</span><strong>App integration</strong><p>Server URL in settings, the sync tick in the scheduler, status in the apps.</p></li>
    <li><span>Phase 4</span><strong>Attachments</strong><p>Lazy fetch on demand, upload of new attachments, cache eviction.</p></li>
    <li><span>Phase 5</span><strong>Hardening</strong><p>TLS docs, multiple boards per server, SSE push to replace polling.</p></li>
  </ul>
</section>

<section class="credits" id="credits">
  <h2>Credits</h2>
  <div class="credit-grid">
    <article class="upstream">
      <p class="who">The original</p>
      <h3>OpenBoard — by Igor Syrbu</h3>
      <p>The app, its Rust core, the native macOS/Windows/Linux clients, the CLI and MCP server,
      and the change-feed replication this fork builds on. Free software under the MIT license.</p>
      <p class="links"><a href="{upstream}">github.com/igorsyrbu/openboard</a> · <a href="{upstream_site}">the original website</a></p>
    </article>
    <article class="forked">
      <p class="who">This fork</p>
      <h3>OpenBoard Client–Server</h3>
      <p>The server half — <code>openboard serve</code>, the HTTP API, and the sync design — plus
      this website, rendered by a small Rust program in <code>site/</code>. Same MIT license.</p>
      <p class="links"><a href="{fork}">github.com/rolandh15/openboard-client-server</a></p>
    </article>
  </div>
</section>

</main>

<footer>
  <p><svg class="mark" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="7" height="16" rx="1.5"/><rect x="14" y="4" width="7" height="9" rx="1.5"/><rect x="14" y="17" width="7" height="3" rx="1.5"/></svg>
  OpenBoard Client–Server · free software under the MIT license · built on <a href="{upstream}">OpenBoard</a> by Igor Syrbu</p>
  <p class="fine">Phase 2 of 5 · <a href="{fork}">source</a> · <a href="{upstream_site}">original site</a></p>
</footer>

<script src="main.js"></script>
</body>
</html>
"##,
        fork = FORK,
        upstream = UPSTREAM,
        upstream_site = UPSTREAM_SITE,
    )
}

fn styles() -> String {
    r#"/* Slate and amber: quiet grotesque headings, a serif accent, ruled terminal. */
:root {
  --slate: #1c2230;
  --slate-2: #242c3d;
  --ink: #141926;
  --night: #10141f;
  --amber: #e8a33d;
  --amber-2: #f2b95c;
  --paper: #f4f1ec;
  --paper-2: #eae6df;
  --line: rgba(20, 25, 38, 0.12);
  --text: #454c5e;
  --muted: #767d90;
  --display: "Bricolage Grotesque", ui-sans-serif, system-ui, sans-serif;
  --serif: "Instrument Serif", Georgia, serif;
  --body: Inter, ui-sans-serif, system-ui, -apple-system, sans-serif;
  --mono: "JetBrains Mono", ui-monospace, "SF Mono", Menlo, monospace;
}
* { box-sizing: border-box; }
html { scroll-behavior: smooth; -webkit-text-size-adjust: 100%; background: var(--paper); }
body { margin: 0; background: var(--paper); color: var(--text); font: 16px/1.65 var(--body); -webkit-font-smoothing: antialiased; }
img, svg { display: block; max-width: 100%; }
a { color: inherit; text-decoration: none; }
h1, h2, h3, p, ol, ul, dl, dd, pre { margin: 0; }
ul, ol { padding: 0; list-style: none; }
code { font: 500 0.85em var(--mono); padding: 2px 6px; border-radius: 5px; background: rgba(28, 34, 48, 0.08); color: var(--ink); white-space: nowrap; }

/* Header */
.top { position: sticky; top: 0; z-index: 10; display: flex; align-items: center; justify-content: space-between; gap: 16px; padding: 14px clamp(20px, 5vw, 64px); background: color-mix(in srgb, var(--paper) 88%, transparent); backdrop-filter: blur(10px); border-bottom: 1px solid var(--line); }
.brand { display: flex; align-items: center; gap: 10px; font: 600 15px var(--display); color: var(--ink); letter-spacing: -0.01em; }
.brand em { font: italic 400 15px var(--serif); color: var(--muted); margin-left: 2px; }
.mark { width: 22px; height: 22px; fill: var(--slate); }
.top nav { display: flex; align-items: center; gap: clamp(14px, 2.5vw, 28px); font-size: 14px; font-weight: 500; color: var(--muted); }
.top nav a:hover { color: var(--ink); }
.top nav .gh svg { width: 18px; height: 18px; fill: currentColor; }

/* Hero */
.hero { max-width: 880px; margin: 0 auto; padding: clamp(72px, 12vh, 140px) clamp(20px, 5vw, 64px) clamp(56px, 8vh, 96px); }
.kicker { font: 500 13px var(--mono); letter-spacing: 0.04em; text-transform: uppercase; color: var(--amber); margin-bottom: 22px; }
.kicker a { border-bottom: 1px solid color-mix(in srgb, var(--amber) 45%, transparent); }
h1 { font: 600 clamp(40px, 7vw, 76px)/1.04 var(--display); letter-spacing: -0.03em; color: var(--ink); }
h1 .serif { font: italic 400 1.02em var(--serif); letter-spacing: -0.01em; color: var(--slate-2); }
.lede { max-width: 620px; margin-top: 26px; font-size: 18px; line-height: 1.7; }
.cta { display: flex; flex-wrap: wrap; gap: 12px; margin-top: 34px; }
.button { display: inline-block; padding: 12px 22px; border-radius: 9px; background: var(--slate); color: var(--paper); font: 600 15px var(--body); transition: transform 0.15s ease, background 0.15s ease; }
.button:hover { background: var(--ink); transform: translateY(-1px); }
.button.ghost { background: transparent; color: var(--ink); border: 1px solid var(--line); }
.button.ghost:hover { border-color: var(--slate); }
.facts { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 1px; margin-top: clamp(48px, 7vh, 80px); background: var(--line); border: 1px solid var(--line); border-radius: 12px; overflow: hidden; }
.facts div { background: var(--paper); padding: 18px 20px; }
.facts dt { font: 500 12px var(--mono); text-transform: uppercase; letter-spacing: 0.05em; color: var(--muted); }
.facts dd { margin-top: 6px; font: 600 17px var(--display); color: var(--ink); }

/* Sections */
section { padding: clamp(64px, 10vh, 120px) clamp(20px, 5vw, 64px); }
section > h2 { max-width: 1080px; margin: 0 auto 14px; font: 600 clamp(28px, 4vw, 44px)/1.1 var(--display); letter-spacing: -0.02em; color: var(--ink); }
.sub { max-width: 1080px; margin: 0 auto 40px; color: var(--muted); max-width: 640px; }
.story { background: var(--paper-2); }
.story-grid { max-width: 1080px; margin: 40px auto 0; display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: 28px; }
.story-grid article { border-top: 2px solid var(--slate); padding-top: 18px; }
.story-grid h3 { font: 600 19px var(--display); color: var(--ink); margin-bottom: 10px; }
.story-grid p { font-size: 15px; }

/* API */
.routes { max-width: 1080px; margin: 0 auto; display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr)); gap: 1px; background: var(--line); border: 1px solid var(--line); border-radius: 12px; overflow: hidden; }
.route { display: flex; flex-direction: column; gap: 6px; background: var(--paper); padding: 16px 18px; }
.route code { align-self: flex-start; background: var(--slate); color: var(--paper); }
.route span { font-size: 14px; color: var(--muted); }
.term { max-width: 1080px; margin: 40px auto 0; border-radius: 12px; overflow: hidden; background: var(--night); box-shadow: 0 24px 60px -30px rgba(16, 20, 31, 0.5); }
.term-bar { display: flex; align-items: center; gap: 7px; padding: 12px 16px; background: var(--slate-2); }
.term-bar i { width: 11px; height: 11px; border-radius: 50%; background: #3a4356; }
.term-bar span { margin-left: 10px; font: 500 12px var(--mono); color: var(--muted); }
.term pre { padding: 20px 22px; overflow-x: auto; font: 400 13.5px/1.7 var(--mono); color: #cdd3e0; }
.term code { background: none; padding: 0; color: inherit; white-space: pre; }
.term .dim { color: #6b7386; }

/* Sync */
.sync { background: var(--slate); color: #b9c0cf; }
.sync h2 { color: var(--paper); }
.steps { max-width: 720px; margin: 44px auto 0; display: grid; gap: 26px; }
.steps li { display: flex; gap: 18px; }
.steps .n { flex: none; width: 34px; height: 34px; border-radius: 50%; border: 1px solid #3a4356; display: grid; place-items: center; font: 600 14px var(--mono); color: var(--amber); }
.steps h3 { font: 600 17px var(--display); color: var(--paper); margin-bottom: 4px; }
.steps p { font-size: 15px; }
.diagram { max-width: 720px; margin: 48px auto 0; }
.diagram pre { font: 400 12.5px/1.5 var(--mono); color: #8b93a7; overflow-x: auto; }

/* Roadmap */
.phases { max-width: 1080px; margin: 40px auto 0; display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); gap: 20px; }
.phases li { border: 1px solid var(--line); border-radius: 12px; padding: 18px; background: var(--paper); }
.phases li.done { border-color: var(--amber); box-shadow: inset 0 0 0 1px var(--amber); }
.phases span { font: 500 12px var(--mono); text-transform: uppercase; letter-spacing: 0.05em; color: var(--muted); }
.phases li.done span { color: var(--amber); }
.phases strong { display: block; margin-top: 6px; font: 600 17px var(--display); color: var(--ink); }
.phases p { margin-top: 8px; font-size: 14px; color: var(--muted); }

/* Credits */
.credits { background: var(--paper-2); }
.credit-grid { max-width: 1080px; margin: 40px auto 0; display: grid; grid-template-columns: repeat(auto-fit, minmax(300px, 1fr)); gap: 28px; }
.credit-grid article { border-radius: 14px; padding: 28px; border: 1px solid var(--line); }
.credit-grid .upstream { background: var(--slate); color: #b9c0cf; border-color: var(--slate); }
.credit-grid .upstream h3 { color: var(--paper); }
.credit-grid .who { font: 500 12px var(--mono); text-transform: uppercase; letter-spacing: 0.06em; color: var(--amber); margin-bottom: 10px; }
.credit-grid h3 { font: 600 21px var(--display); color: var(--ink); margin-bottom: 10px; }
.credit-grid p { font-size: 15px; }
.credit-grid .links { margin-top: 16px; font: 500 13.5px var(--mono); }
.credit-grid .links a { border-bottom: 1px solid currentColor; }

/* Footer */
footer { border-top: 1px solid var(--line); padding: 34px clamp(20px, 5vw, 64px) 44px; display: flex; flex-wrap: wrap; gap: 12px; align-items: center; justify-content: space-between; font-size: 14px; color: var(--muted); }
footer p { display: flex; align-items: center; gap: 10px; }
footer .mark { width: 18px; height: 18px; }
footer a { border-bottom: 1px solid var(--line); }
footer a:hover { color: var(--ink); }
.fine { font: 400 13px var(--mono); }

/* Reveal */
.reveal { opacity: 0; transform: translateY(14px); transition: opacity 0.6s ease, transform 0.6s cubic-bezier(0.22, 1, 0.36, 1); }
.reveal.in { opacity: 1; transform: none; }
@media (prefers-reduced-motion: reduce) {
  html { scroll-behavior: auto; }
  .reveal { opacity: 1; transform: none; transition: none; }
}
@media (max-width: 640px) {
  .top nav a:not(.gh) { display: none; }
  .facts { grid-template-columns: 1fr 1fr; }
}
"#
    .to_string()
}

fn main_js() -> String {
    r#"// Reveal sections as they scroll into view; reduced motion keeps everything visible.
const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
const targets = document.querySelectorAll(".story-grid article, .route, .steps li, .phases li, .credit-grid article");
if (!reduced && "IntersectionObserver" in window) {
  targets.forEach((el) => el.classList.add("reveal"));
  const observer = new IntersectionObserver(
    (entries) => entries.forEach((entry) => {
      if (entry.isIntersecting) { entry.target.classList.add("in"); observer.unobserve(entry.target); }
    }),
    { threshold: 0.15 }
  );
  targets.forEach((el) => observer.observe(el));
}
"#
    .to_string()
}