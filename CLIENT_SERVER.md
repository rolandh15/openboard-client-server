# Client–server OpenBoard

OpenBoard is local-first: every app, the CLI, and MCP talk to one SQLite file. A *client–server*
deployment adds a server process that owns the authoritative copy of the board and a set of client
machines that keep a local cache, replicate with the server over HTTP, and keep working offline.

The design reuses the replication stack OpenBoard already ships — the change feed, hybrid logical
clocks, per-field last-writer-wins `apply`, and the discard machinery — and gives it a new transport
and an authority. Nothing about conflict semantics is invented here.

```
                 ┌────────────────────────────┐
                 │  server (openboard serve)  │
                 │  authoritative SQLite      │
                 │  HTTP: rpc · changes ·     │
                 │        apply · snapshot ·  │
                 │        attachments         │
                 └─────▲──────────────▲───────┘
              push/pull│              │push/pull
        ┌──────────────┴───┐    ┌─────┴──────────────┐
        │ client (cache)   │    │ client (cache)     │
        │ local SQLite +   │    │ local SQLite +     │
        │ attachment cache │    │ attachment cache   │
        │ apps · CLI · MCP │    │ apps · CLI · MCP   │
        └──────────────────┘    └────────────────────┘
```

## Why this shape

The codebase already contains a complete replication framework, built for the S3 connector:

- **`change_feed`** — an append-only table, one row per field-level write, written by the same
  `db` write helpers every code path uses, so no write can escape it.
- **Hybrid logical clocks** (`clock.rs`) — `<wall-ms>-<counter>-<device>`, monotonic,
  string-sortable, with a 24 h skew guard.
- **`apply`** — replays change lines into a store: per-field last-writer-wins by clock, losers kept
  in history, duplicates idempotent, duplicate task numbers renumbered.
- **`discard`** — unwinds a device's own unsent changes.
- **`connector_state`** — per-peer cursors (`position`), already used by the S3 connector.

The S3 connector is a 653-line Python program that shuttles these lines through a bucket by
shelling out to the CLI. A client–server deployment replaces the bucket with an HTTP endpoint and
the shelling out with direct calls: the server is the hub every client converges through, and each
client remains a full peer with its own device id.

## The server

```
openboard serve [--bind HOST:PORT] [--token TOKEN]
```

A headless daemon, in the same role as `openboard connector serve`: one process, file-locked store,
no UI. It binds an HTTP/1.1 listener (hand-rolled on `std::net`, one thread per connection, no new
dependencies — the core crate ships no async runtime and the culture is stdlib-first) and serves:

| Route | Method | Purpose |
|---|---|---|
| `/health` | GET | Liveness, device id, `data_version`. No auth. |
| `/rpc` | POST | Any store method: `{"method": "create_project", "args": {...}}` |
| `/changes` | GET | Change feed as NDJSON: `?since=SEQ&limit=N&skip_device=ID&connector=NAME` |
| `/apply` | POST | Change lines (NDJSON body) applied in one transaction |
| `/snapshot` | GET | The whole board as the export JSON |
| `/snapshot` | POST | Replace the store's contents from an export JSON body |
| `/attachments/<key>` | GET | Attachment bytes by storage key |
| `/attachments/<key>` | PUT | Upload attachment bytes (metadata travels separately) |

`/rpc` reuses `ffi::dispatch` — the same JSON-in/JSON-out method table the Windows app already
calls through the C ABI. A remote client is just another caller of the store.

### Authentication

Every route except `/health` requires `Authorization: Bearer <token>`. Token resolution, in order:

1. `--token` on the command line,
2. `OPENBOARD_SERVER_TOKEN` in the environment,
3. the file `server.token` beside the store — read if present, otherwise generated (a random UUID),
   written with owner-only permissions.

The default bind is `127.0.0.1:4242`; pass `--bind 0.0.0.0:4242` (or a specific LAN address) to
serve other machines. The token is the only gate, so a non-loopback bind should sit on a trusted
network or behind TLS.

A non-loopback bind also needs the host's firewall to allow the port. ufw's default INPUT policy
drops TCP SYNs in silence: ping still answers (ICM is permitted), the host's own curl still works,
and the client only sees `connection timed out` while the server log shows nothing at all. Allow
the port on the interface the clients arrive on — `ufw allow in on <iface> proto tcp to any port
4242`. A client in a VM behind a docker bridge arrives on the bridge interface (e.g. `br-043f…`),
not `eth0`; check with `ufw status numbered` when a connect times out.

## Replication model

Clients and the server are peers on the change feed. The server is the *authority* in the sense
that it is the single point every copy converges through; it is not a special writer — the server
applies client lines like any other store does.

Each client keeps two cursors (in `connector_state`, under the peer name `server`):

- **push cursor** — how far it has uploaded its own change lines,
- **pull cursor** — how far it has downloaded the server's feed.

A sync round:

1. **Push** — `GET /changes?since=<push cursor>&skip_device=<own device>` is *not* what the client
   uploads; the client uploads its own new lines (`POST /apply` on the server) since the push
   cursor, then advances the cursor to the last `seq` it sent.
2. **Pull** — `GET /changes?since=<pull cursor>&skip_device=<own device>` returns every line made
   by other devices (and the server's own applies of previously received lines, which `apply`
   recognizes as duplicates). The client applies them locally and advances the pull cursor.
3. The apps' existing once-a-second `PRAGMA data_version` poll notices the applied lines and
   reloads — no app render logic changes.

Conflicts resolve with the inherited semantics: per-field last-writer-wins by hybrid logical
clock, loser values preserved in history, clock skew beyond 24 h rejected, idempotent replays via
the feed's line ids. A client that was offline for a week converges by applying what it missed; a
client whose writes lost a conflict keeps them in history like any S3 peer does.

### Bootstrap

A new client starts empty. `ProjectStore::open` refuses a missing file only in the CLI, so the
client creates its cache and imports:

1. `GET /snapshot` — the full board as export JSON,
2. `POST` the same JSON into the local store (`import_json`, Replace mode),
3. optionally fetch attachments for the tasks it will show (below).

After bootstrap the client is at the server's feed head; the pull cursor starts there, and the push
cursor is set so the client does not re-upload its (empty) history.

### Attachments

Attachment bytes live in `<store dir>/attachments/<storage key>` and are deliberately excluded from
the change feed (metadata and bytes travel on different channels). The server exposes them by
storage key:

- `GET /attachments/<key>` serves the file if it exists; the attachment row's MIME type is used
  when the row is present, `application/octet-stream` otherwise. A missing file is a 404.
- `PUT /attachments/<key>` writes the file (validated storage key, `MAX_ATTACHMENT_BYTES` cap).
  The attachment *row* arrives with task data through the feed or a snapshot; the byte upload is
  decoupled from it, so a client can push bytes before or after the row converges.

Clients cache downloads locally and fetch lazily; full attachment sync is phase 4 (see below).

## Client

```
openboard connect <url> [--token T]   # configure: save url + token, bootstrap if empty
openboard connect                     # status: config, cursors, and a health ping
openboard sync                        # one sync round: push own lines, pull the rest
openboard sync --loop [--interval N]  # daemon: sync every N seconds (default 5)
```

The token comes from `--token`, then `OPENBOARD_SERVER_TOKEN`, then the one a previous connect
saved for the same URL. A store with data of its own keeps it: the first sync pushes its lines and
pulls the server's feed from the start, and the feed's own merge settles the rest. Each cursor is
saved after every batch, so a round that dies half way picks up where it left off.

Phase 2 ships the client sync loop (`core/src/sync.rs`, `openboard connect` / `sync`); phase 3
wires it into the apps (the settings screen gains a server URL field; the scheduler thread gains
the sync tick). The CLI and MCP keep working against the local cache exactly as they do today —
that is the point of the cache design.

## In the apps

Each app grows a server and keeps a client sync, without the command line:

- **Linux** — a **Server** row in the Settings modal (and Ctrl K), plus a **Serve and sync…** item
  in the app menu; the dialog is `dialogs/server.rs`. While a server runs or a client is connected,
  the once-a-second tick also runs one sync round.
- **Windows** — Settings gains a **Server** tab (`ServerPanel.cs`, following the Connector tab),
  the same controls, run off the UI thread.
- **macOS** — Settings › **Server** (`ServerSettings.swift`), the same two cards, plus a
  **Serve and sync…** item in the app menu; the typed `ServerBridge` (uniffi) carries the status
  lines and the report.

The controls are the same everywhere:

- **Serving** — a bind address (default `127.0.0.1:4242`), Start/Stop, and the token (masked in
  the status, shown on demand; **New token** rotates it — a running server keeps the token it
  started with until it restarts). The bind is remembered in `connector_state` under the peer
  `serve`, so it survives restarts; a `0.0.0.0` bind shows the firewall note above.
- **Connecting** — a server URL and its token: **Connect** saves them and bootstraps an empty
  board from the server's snapshot; **Reconnect** re-handshakes. **Sync now** runs one round and
  ends in a report (pushed, pulled, applied, and any older, skipped, refused, renumbered);
  **Disconnect** forgets the server and resets both cursors — the board's own items stay, and a
  later Reconnect pushes its history again. The status line shows the device, the server's
  health, and the pushed and pulled timestamps.

All of it goes through the same core: the process-global serve registry in `core/src/server.rs`
(`serve_bg`, `info`, `regenerate_token`, the persisted bind), the client half in `core/src/sync.rs`
(`connect`, `status`, `now`, `disconnect`), and the eight FFI cases `server_info`, `server_start`,
`server_stop`, `server_regenerate_token`, `sync_connect`, `sync_status`, `sync_now`, and
`sync_disconnect` — the Mac app the typed `ServerBridge` on top.

## Design decisions

**No trait extraction.** `ProjectStore` is a struct with ~100 inherent methods and no trait; the
tempting move is to introduce `trait BoardStore` and implement a remote proxy. Rejected for now:
every consumer (mac FFI, Windows FFI, Linux, CLI, MCP) would have to go through it, for no
capability the cache design doesn't already give — local stores keep full in-process speed, and
replication is a background concern, not a type-system one. The seam map (see `docs` history / the
fork's planning notes) keeps this option open if a thin-client mode is ever wanted.

**Hand-rolled HTTP.** The protocol is one JSON dialect over a handful of routes; a framework would
add an async runtime the rest of the crate has never used. `std::net::TcpListener`, one thread per
connection, `Connection: close`, Content-Length bodies. Parsing and serving are ~200 lines with
tests.

**The server writes nothing of its own.** It applies client lines and serves reads; its actor is
`server` so anything it does record is attributable. Authority comes from being the convergence
point, not from veto power — which is what makes offline clients and LWW work without a leader.

**Cursors live in `connector_state`.** The table already keys per-peer positions; the sync loop
uses the peer name `server` and reuses the existing accessor instead of adding a settings table.

## Roadmap

- **Phase 1 — server** (this branch): `openboard serve`, the HTTP API, token handling, tests.
- **Phase 2 — client sync** (this branch): `openboard connect` / `sync`, bootstrap, cursors,
  push/pull loop — done, with tests for bootstrap, both directions, two clients, conflicts, and
  a dead server.
- **Phase 3 — app integration** (this branch): serve and sync from the UI in all three apps —
  the Server settings, the menu item, and the once-a-second tick carrying the sync round
  (see *In the apps*).
- **Phase 4 — attachments**: lazy fetch on demand, upload of new attachments, cache eviction.
- **Phase 5 — hardening**: TLS/reverse-proxy docs, multiple boards per server, watch-mode push
  (SSE) to replace client polling.