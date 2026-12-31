# openboard-client-server · site

A small Rust program that renders the fork's landing page into plain HTML, CSS, and
JavaScript — no build step on the output side, no framework, no template engine.
`site build` writes `site/_out/`, which the Pages workflow publishes.

## Why Rust

The core crate already speaks Rust and ships a `build.rs` that generates the agent
guide at compile time; the site follows the same pattern. One binary, `cargo run`,
and the HTML on disk is exactly what the program printed — diffable, reviewable, no
minifier in the loop.

## Layout

```
site/
  src/main.rs     the whole program: content, markup, and the stylesheet
  _out/           build output (gitignored), published by the Pages workflow
```

## Build and preview

```bash
cd site
cargo run            # writes _out/
python3 -m http.server 4173 --directory _out
```

Then open <http://localhost:4173/>.

## Credits

OpenBoard is by [Igor Syrbu](https://github.com/igorsyrbu) — the original app, its
Rust core, the native macOS/Windows/Linux clients, the CLI and MCP server, and the
change-feed replication this fork builds on. This fork adds the client–server layer
(`openboard serve`, the HTTP API, and the sync design in `CLIENT_SERVER.md`) and its
own website. The upstream project and its MIT license are credited on the page and
in the footer of every build.