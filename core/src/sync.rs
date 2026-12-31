//! The client half of a client–server board: `openboard connect` and `openboard sync`.
//!
//! A client keeps a local [`ProjectStore`] as a cache and converges through the server (the
//! `openboard serve` side) over the same small HTTP/1.1 API the server hand-rolls: one sync
//! round pushes this device's own change lines (since its push cursor) into `POST /apply` and
//! pulls everyone else's (`GET /changes?since=…&skip_device=…`) into the cache. Conflict rules
//! are the feed's own — per-field last-writer-wins by clock, losers kept in history, replays
//! idempotent. See `CLIENT_SERVER.md` for the protocol and the roadmap.
//!
//! The configuration and the two cursors live in the store's `connector_state` under the peer
//! name `server`: device-local, never exported, never in the feed.
//!
//! The HTTP client is the request side of [`crate::server`]: hand-rolled on `std::net`, one
//! request per connection, `Connection: close`, no dependencies — the same culture, the same
//! reason (the core ships no async runtime). `http://` only for now; TLS is phase 5, and a
//! reverse proxy covers it until then.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use crate::error::CoreError;
use crate::transfer::ImportMode;
use crate::{ProjectStore, apply};

/// The peer name the client keeps its config and cursors under, in `connector_state`.
pub const PEER: &str = "server";

const BATCH: usize = 500;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = crate::model::MAX_ATTACHMENT_BYTES as usize + 1024;

/// What this device keeps for its server: where it is and how in, and the two cursors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub url: String,
    pub token: String,
    /// How far this device has uploaded its own change lines.
    pub push: i64,
    /// How far it has downloaded the server's feed.
    pub pull: i64,
}

/// `http://host[:port][/prefix]`, parsed. The port defaults to 80; the prefix stays empty
/// unless the URL carries one, and is put in front of every route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    host: String,
    port: u16,
    prefix: String,
}

impl Url {
    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn route(&self, path: &str) -> String {
        format!("{}{}", self.prefix, path)
    }
}

pub fn parse_url(raw: &str) -> Result<Url, CoreError> {
    let raw = raw.trim();
    let (scheme, rest) = raw
        .split_once("://")
        .ok_or_else(|| CoreError::invalid(format!("'{raw}' is not a server URL: use http://host[:port].")))?;
    if !scheme.eq_ignore_ascii_case("http") {
        let message = if scheme.eq_ignore_ascii_case("https") {
            format!(
                "'{raw}' is https, and the sync client carries no TLS yet (phase 5): use http:// directly, or put a reverse proxy in front of the server."
            )
        } else {
            format!("'{scheme}://' is not a server scheme: use http://host[:port].")
        };
        return Err(CoreError::invalid(message));
    }
    let (authority, prefix) = match rest.split_once('/') {
        Some((authority, prefix)) => {
            let prefix = prefix.trim_end_matches('/');
            (authority, if prefix.is_empty() { String::new() } else { format!("/{prefix}") })
        }
        None => (rest, String::new()),
    };
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| CoreError::invalid(format!("'{raw}' has an unclosed '[' around its host.")))?;
        let port = match after.strip_prefix(':') {
            Some(port) => port,
            None => {
                if after.is_empty() {
                    "80"
                } else {
                    return Err(CoreError::invalid(format!("'{after}' is not a port in {raw}.")));
                }
            }
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, port),
            None => (authority, "80"),
        }
    };
    let port: u16 = port.parse().map_err(|_| CoreError::invalid(format!("'{port}' is not a port in {raw}.")))?;
    if host.is_empty() {
        return Err(CoreError::invalid(format!("'{raw}' names no host.")));
    }
    Ok(Url { host: host.to_string(), port, prefix })
}

/// What `connector_state` held, read back as a config.
fn parse_state(state: &HashMap<String, String>) -> Option<Config> {
    let text = |key: &str| state.get(key).and_then(|value| serde_json::from_str::<Value>(value).ok());
    let url = text("url")?.as_str()?.to_string();
    let token = text("token")?.as_str()?.to_string();
    let push = text("push")?.as_i64()?;
    let pull = text("pull")?.as_i64()?;
    Some(Config { url, token, push, pull })
}

/// The stored config, when this device is connected.
pub fn load_config(store: &ProjectStore) -> Result<Option<Config>, CoreError> {
    Ok(parse_state(&store.connector_state(PEER.into())?))
}

fn save(store: &ProjectStore, config: &Config) -> Result<(), CoreError> {
    let mut set = HashMap::new();
    set.insert("url".into(), serde_json::to_string(&config.url).unwrap_or_else(|_| "\"\"".into()));
    set.insert("token".into(), serde_json::to_string(&config.token).unwrap_or_else(|_| "\"\"".into()));
    set.insert("push".into(), config.push.to_string());
    set.insert("pull".into(), config.pull.to_string());
    store.set_connector_state(PEER.into(), set, Vec::new(), false)?;
    Ok(())
}

/// `openboard connect <url> [--token TOKEN]`: save the server, and bootstrap when the store is
/// empty. A store with data of its own keeps it — the first sync pushes it and pulls the
/// server's feed from the start, and the feed's own merge settles the rest. The token comes
/// from `--token`, then `OPENBOARD_SERVER_TOKEN`, then the one a previous connect saved for
/// the same URL.
pub fn connect(store: &ProjectStore, url: &str, token: Option<String>) -> Result<Value, CoreError> {
    let parsed = parse_url(url)?;
    let previous = load_config(store)?;
    let token = token
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .or_else(|| {
            std::env::var("OPENBOARD_SERVER_TOKEN")
                .ok()
                .map(|token| token.trim().to_string())
                .filter(|token| !token.is_empty())
        })
        .or_else(|| {
            let previous = previous.as_ref().filter(|old| old.url == url.trim())?;
            Some(previous.token.clone())
        })
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            CoreError::invalid(
                "No token for the server: pass --token TOKEN, or set OPENBOARD_SERVER_TOKEN, \
                 or connect to the URL it already has one for.",
            )
        })?;
    let mut config = Config {
        url: url.trim().to_string(),
        token,
        // A reconnect to the URL it already knows keeps its cursors; a new URL starts from
        // scratch, so the first sync pushes everything and pulls the server's feed whole.
        push: previous.as_ref().map_or(0, |old| old.push),
        pull: previous.as_ref().map_or(0, |old| old.pull),
    };
    let reconnect = previous.as_ref().is_some_and(|old| old.url == config.url);
    let mut bootstrapped = false;
    if !reconnect {
        // Health first, the snapshot second: the snapshot taken after the health answer covers
        // every line up to the feed head, so the pull cursor starts there without a gap.
        let health = health(&parsed, &config.token)?;
        if store.projects(true)?.is_empty() {
            let head = health.get("feed").and_then(Value::as_i64).unwrap_or(0);
            let snapshot = checked(&parsed, &config.token, "GET", "/snapshot", &[])?;
            let text = String::from_utf8(snapshot)
                .map_err(|_| CoreError::invalid("The server's snapshot is not valid UTF-8."))?;
            store.import_json(text, ImportMode::Replace)?;
            // The import wrote feed rows of its own; the push cursor starts past them, so a
            // bootstrap never re-uploads what it just downloaded.
            config.push = store.latest_change()?;
            config.pull = head;
            bootstrapped = true;
        }
    }
    save(store, &config)?;
    let health = health(&parsed, &config.token)?;
    Ok(json!({
        "connected": true,
        "url": config.url,
        "bootstrapped": bootstrapped,
        "reconnected": reconnect,
        "device": store.device()?,
        "push": config.push,
        "pull": config.pull,
        "server": health,
    }))
}

/// `openboard connect` on its own: the stored config, the two cursors, and a health ping.
pub fn status(store: &ProjectStore) -> Result<Value, CoreError> {
    let Some(config) = load_config(store)? else {
        return Ok(json!({
            "connected": false,
            "usage": "openboard connect http://host:port --token TOKEN",
        }));
    };
    let mut answer = json!({
        "connected": true,
        "url": config.url,
        "device": store.device()?,
        "push": config.push,
        "pull": config.pull,
        "token": masked(&config.token),
    });
    let server = parse_url(&config.url).and_then(|url| health(&url, &config.token));
    answer["server"] = match server {
        Ok(value) => value,
        Err(error) => json!({ "ok": false, "error": error.to_string() }),
    };
    Ok(answer)
}

/// The undo of `connect`: forget the server, its token copy, and both cursors. The store's own
/// lines stay; the server keeps its copies.
pub fn disconnect(store: &ProjectStore) -> Result<(), CoreError> {
    store.set_connector_state(PEER.into(), HashMap::new(), Vec::new(), true)?;
    Ok(())
}

/// What one sync round did. `applied`, `older`, `skipped`, `refused`, and `renumbered` are what
/// this store made of the lines it pulled (a refused pushed line counts here too, as the
/// server's answer says); `push` and `pull` are the cursors after the round.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub pushed: u32,
    pub pulled: u32,
    pub applied: u32,
    pub older: u32,
    pub skipped: u32,
    pub refused: u32,
    pub renumbered: u32,
    pub push: i64,
    pub pull: i64,
}

/// One sync round: push this device's own lines, then pull everyone else's. Each cursor is saved
/// after every batch, so a round that dies half way picks up where it left off.
pub fn sync_once(store: &ProjectStore) -> Result<Report, CoreError> {
    let Some(mut config) = load_config(store)? else {
        return Err(CoreError::invalid(
            "This store isn't connected: run `openboard connect http://host:port --token TOKEN` first.",
        ));
    };
    let url = parse_url(&config.url)?;
    let device = store.device()?;
    let mut report = Report { push: config.push, pull: config.pull, ..Default::default() };

    // Push: this device's own lines since the push cursor. A line applied from the server keeps
    // its origin and its author's device, so it never comes back; the cursor still moves past
    // whole batches when a batch held none of ours.
    let mut push = config.push;
    loop {
        let batch = store.changes_for(push, BATCH as u32, "", "")?;
        if batch.is_empty() {
            break;
        }
        let count = batch.len();
        let head = batch.last().and_then(|line| line.get("seq")).and_then(Value::as_i64).unwrap_or(push);
        let lines: Vec<Value> = batch
            .into_iter()
            .filter(|line| {
                line.get("device").and_then(Value::as_str) == Some(device.as_str())
                    && line.get("origin").and_then(Value::as_str).unwrap_or("").is_empty()
            })
            .collect();
        if !lines.is_empty() {
            let answer = checked(&url, &config.token, "POST", "/apply", &ndjson(&lines))?;
            let summary: apply::Summary = serde_json::from_slice(&answer).unwrap_or_default();
            report.pushed += lines.len() as u32;
            // A line the server refuses stays refused: the cursor moves on, and the reason is
            // in the server's feed, not here.
            report.refused += summary.refused;
        }
        push = head;
        config.push = head;
        save(store, &config)?;
        if count < BATCH {
            break;
        }
    }

    // Pull: everyone else's lines since the pull cursor, without this device's own.
    let mut pull = config.pull;
    loop {
        let path = format!("/changes?since={pull}&limit={BATCH}&skip_device={device}");
        let body = checked(&url, &config.token, "GET", &url.route(&path), &[])?;
        let lines: Vec<Value> = String::from_utf8_lossy(&body)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
            .filter(Value::is_object)
            .collect();
        if lines.is_empty() {
            break;
        }
        let head = lines.last().and_then(|line| line.get("seq")).and_then(Value::as_i64).unwrap_or(pull);
        let summary = store.apply_changes(&lines)?;
        report.pulled += lines.len() as u32;
        report.applied += summary.applied;
        report.older += summary.older;
        report.skipped += summary.skipped;
        report.refused += summary.refused;
        report.renumbered += summary.renumbered;
        pull = head;
        config.pull = head;
        save(store, &config)?;
        if lines.len() < BATCH {
            break;
        }
    }
    report.push = push;
    report.pull = pull;
    Ok(report)
}

fn ndjson(lines: &[Value]) -> Vec<u8> {
    let mut body = Vec::new();
    for line in lines {
        if let Ok(text) = serde_json::to_string(line) {
            body.extend_from_slice(text.as_bytes());
            body.push(b'\n');
        }
    }
    body
}

pub(crate) fn health(url: &Url, token: &str) -> Result<Value, CoreError> {
    let body = checked(url, token, "GET", "/health", &[])?;
    serde_json::from_slice(&body).map_err(|_| CoreError::invalid("The server's /health answer is not JSON."))
}

fn masked(token: &str) -> String {
    let shown: String = token.chars().take(4).collect();
    if token.chars().count() <= shown.chars().count() { shown } else { format!("{shown}…") }
}

struct Reply {
    status: u16,
    body: Vec<u8>,
}

/// One request, one connection: the head, the body, and the answer. A non-2xx status becomes an
/// error carrying the server's own message when it sent one.
fn checked(url: &Url, token: &str, method: &str, path: &str, body: &[u8]) -> Result<Vec<u8>, CoreError> {
    let Reply { status, body } = request(url, token, method, path, body)?;
    if (200..300).contains(&status) {
        return Ok(body);
    }
    let detail = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| {
            value.get("error").and_then(|error| error.get("message")).and_then(Value::as_str).map(str::to_string)
        })
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(&body).trim().to_string();
            if text.is_empty() { format!("status {status}") } else { format!("status {status}: {text}") }
        });
    Err(CoreError::invalid(format!("{} {} — the server answered {detail}.", method, url.route(path))))
}

fn request(url: &Url, token: &str, method: &str, path: &str, body: &[u8]) -> Result<Reply, CoreError> {
    let addrs: Vec<_> = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|error| CoreError::invalid(format!("Couldn't resolve '{}': {error}.", url.authority())))?
        .collect();
    let mut stream: Option<TcpStream> = None;
    let mut last = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, CONNECT_TIMEOUT) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(error) => last = Some(error),
        }
    }
    let mut stream = stream.ok_or_else(|| {
        let error = last.map(|error| error.to_string()).unwrap_or_else(|| "no address".into());
        CoreError::invalid(format!("Couldn't reach the server at {}: {error}.", url.authority()))
    })?;
    stream.set_nodelay(true).ok();
    stream.set_write_timeout(Some(CONNECT_TIMEOUT)).ok();
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok();

    let head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        url.route(path),
        url.authority(),
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body))
        .and_then(|_| stream.flush())
        .map_err(|error| CoreError::invalid(format!("The server took the request badly: {error}.")))?;

    // The head, then Content-Length bytes of body (or all of it, when the answer has none).
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let head_end = loop {
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        if raw.len() > MAX_HEADER_BYTES {
            return Err(CoreError::invalid("The server's answer has no end to its headers."));
        }
        let read = stream.read(&mut buf).map_err(|error| {
            CoreError::invalid(format!("The server went quiet mid-answer: {error}. {} {}", method, url.route(path)))
        })?;
        if read == 0 {
            return Err(CoreError::invalid(format!(
                "The server closed the connection without answering. {} {}",
                method,
                url.route(path)
            )));
        }
        raw.extend_from_slice(&buf[..read]);
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    let length: usize = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0)
        .min(MAX_BODY_BYTES);
    let mut body = raw[head_end..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut buf).map_err(|error| {
            CoreError::invalid(format!("The server went quiet mid-answer: {error}. {} {}", method, url.route(path)))
        })?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buf[..read]);
    }
    body.truncate(length.min(body.len()));
    Ok(Reply { status, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectStore;
    use std::net::TcpListener;
    use std::sync::Arc;

    fn temp_store(name: &str) -> (Arc<ProjectStore>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("openboard-sync-{}-{}", name, uuid::Uuid::new_v4().simple()));
        let store = ProjectStore::open(dir.join("OpenBoard.sqlite").to_string_lossy().into_owned()).unwrap();
        (store, dir)
    }

    /// Serves `store` on a free port, like the server's own tests do.
    fn spawn_server(store: Arc<ProjectStore>) -> (u16, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "test-token".to_string();
        let serving = token.clone();
        std::thread::spawn(move || {
            let _ = crate::server::accept_loop(listener, store, serving, None);
        });
        (port, token)
    }

    fn url(port: u16) -> String {
        format!("http://127.0.0.1:{port}")
    }

    fn connect(store: &ProjectStore, port: u16) -> Value {
        crate::sync::connect(store, &url(port), Some("test-token".into())).unwrap()
    }

    fn call(store: &Arc<ProjectStore>, tool: &str, args: Value) -> Value {
        crate::agent::call(store, tool, &args).unwrap()
    }

    fn create_task(store: &Arc<ProjectStore>, project: &str, title: &str) -> Value {
        call(store, "create_task", json!({ "project": project, "title": title, "status": "todo" }))
    }

    fn update_title(store: &Arc<ProjectStore>, id: &str, title: &str) {
        call(store, "update_task", json!({ "id": id, "title": title }));
    }

    fn project_names(store: &ProjectStore) -> Vec<String> {
        store.projects(false).unwrap().into_iter().map(|project| project.name).collect()
    }

    #[test]
    fn urls_parse_and_refuse() {
        let plain = parse_url("http://board.local").unwrap();
        assert_eq!((plain.host.as_str(), plain.port, plain.prefix.as_str()), ("board.local", 80, ""));
        let ported = parse_url("http://192.168.0.5:4242").unwrap();
        assert_eq!((ported.host.as_str(), ported.port), ("192.168.0.5", 4242));
        let prefixed = parse_url("http://board.local:4242/openboard/").unwrap();
        assert_eq!((prefixed.host.as_str(), prefixed.prefix.as_str()), ("board.local", "/openboard"));
        let six = parse_url("http://[::1]:4242").unwrap();
        assert_eq!((six.host.as_str(), six.port), ("::1", 4242));
        assert_eq!(six.authority(), "[::1]:4242");

        for bad in [
            "board.local:4242",
            "https://board.local:4242",
            "ftp://board.local",
            "http://board.local:notaport",
            "http://[::1",
            "http:///path",
        ] {
            assert!(parse_url(bad).is_err(), "{bad} should be refused");
        }
        let tls = parse_url("https://board.local").unwrap_err().to_string();
        assert!(tls.contains("TLS"), "{tls}");
    }

    #[test]
    fn connect_bootstraps_an_empty_store() {
        let (server, server_dir) = temp_store("bootstrap-server");
        let (client, client_dir) = temp_store("bootstrap-client");
        let (port, token) = spawn_server(server.clone());
        server.create_project("Alpha".into()).unwrap();
        let head = server.latest_change().unwrap();
        assert!(head > 0);

        let answer = connect(&client, port);
        assert_eq!(answer["connected"], true);
        assert_eq!(answer["bootstrapped"], true);
        assert_eq!(answer["server"]["feed"], head);
        assert_eq!(answer["pull"], head);
        assert!(answer["push"].as_i64().unwrap() > 0, "the push cursor starts past the import's own rows");
        assert!(project_names(&client).contains(&"Alpha".into()));
        let config = load_config(&client).unwrap().unwrap();
        assert_eq!(config.token, token);
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn a_new_url_bootstraps_and_a_reconnect_keeps_the_cursors() {
        let (server, server_dir) = temp_store("reconnect-server");
        let (client, client_dir) = temp_store("reconnect-client");
        let (port, _) = spawn_server(server.clone());
        server.create_project("Alpha".into()).unwrap();

        let first = connect(&client, port);
        assert_eq!(first["bootstrapped"], true);
        sync_once(&client).unwrap();
        let after = load_config(&client).unwrap().unwrap();

        let again = connect(&client, port);
        assert_eq!(again["reconnected"], true);
        assert_eq!(again["bootstrapped"], false);
        let kept = load_config(&client).unwrap().unwrap();
        assert_eq!((kept.push, kept.pull), (after.push, after.pull));
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn sync_carries_both_ways_and_a_second_round_is_quiet() {
        let (server, server_dir) = temp_store("both-server");
        let (client, client_dir) = temp_store("both-client");
        let (port, _) = spawn_server(server.clone());
        server.create_project("Alpha".into()).unwrap();
        connect(&client, port);

        // Server to client.
        server.create_project("Beta".into()).unwrap();
        let report = sync_once(&client).unwrap();
        assert!(report.pulled >= 1);
        assert_eq!(report.pull, server.latest_change().unwrap(), "the pull cursor lands on the server's head");
        assert!(project_names(&client).contains(&"Beta".into()));

        // Client to server: a project is several lines (the project, its lane, and so on).
        client.create_project("Gamma".into()).unwrap();
        let report = sync_once(&client).unwrap();
        assert!(report.pushed >= 1);
        assert_eq!(report.push, client.latest_change().unwrap(), "the push cursor lands on the head");
        assert!(project_names(&server).contains(&"Gamma".into()));

        // Nothing left to carry.
        let report = sync_once(&client).unwrap();
        assert_eq!((report.pushed, report.pulled, report.applied, report.older, report.refused), (0, 0, 0, 0, 0));
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn two_clients_converge_through_the_server() {
        let (server, server_dir) = temp_store("peers-server");
        let (alice, alice_dir) = temp_store("peers-alice");
        let (bob, bob_dir) = temp_store("peers-bob");
        let (port, _) = spawn_server(server.clone());
        server.create_project("Launch".into()).unwrap();
        connect(&alice, port);
        connect(&bob, port);

        let task = create_task(&alice, "Launch", "Write the sync notes");
        let id = task["id"].as_str().unwrap().to_string();
        sync_once(&alice).unwrap();
        let report = sync_once(&bob).unwrap();
        assert!(report.pulled >= 1);
        let pulled: Vec<Value> = bob.changes_since(0, 500).unwrap();
        let alice_device = alice.device().unwrap();
        assert!(
            pulled.iter().any(|line| line["device"] == alice_device && line["op"] == "create"),
            "Bob's feed carries Alice's line"
        );
        let tasks = call(&bob, "list_tasks", json!({ "project": "Launch", "all": true }));
        assert!(tasks.as_array().unwrap().iter().any(|task| task["title"] == "Write the sync notes"));

        // And back: Bob edits, Alice pulls.
        update_title(&bob, &id, "Write the sync notes, twice");
        sync_once(&bob).unwrap();
        sync_once(&alice).unwrap();
        let alice_task = call(&alice, "get_task", json!({ "id": id }));
        assert_eq!(alice_task["title"], "Write the sync notes, twice");
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&alice_dir).ok();
        std::fs::remove_dir_all(&bob_dir).ok();
    }

    #[test]
    fn the_newer_edit_wins_and_the_loser_keeps_history() {
        let (server, server_dir) = temp_store("conflict-server");
        let (client, client_dir) = temp_store("conflict-client");
        let (port, _) = spawn_server(server.clone());
        server.create_project("Merge".into()).unwrap();
        connect(&client, port);
        let task = create_task(&server, "Merge", "One title");
        let id = task["id"].as_str().unwrap().to_string();
        sync_once(&client).unwrap();

        // Both edit the same field; the client's clock is the newer one.
        update_title(&server, &id, "The server's title");
        std::thread::sleep(std::time::Duration::from_millis(20));
        update_title(&client, &id, "The client's title");

        // One round: the client pushes its newer line (the server applies it over its own) and
        // pulls the server's older line back, which keeps its history as `older`.
        let report = sync_once(&client).unwrap();
        assert_eq!(report.pushed, 1);
        assert!(report.older >= 1, "the client sees the server's older line and keeps its history");

        let server_task = call(&server, "get_task", json!({ "id": id }));
        let client_task = call(&client, "get_task", json!({ "id": id }));
        assert_eq!(server_task["title"], "The client's title");
        assert_eq!(client_task["title"], "The client's title");
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn a_store_with_data_merges_instead_of_bootstrapping() {
        let (server, server_dir) = temp_store("merge-server");
        let (client, client_dir) = temp_store("merge-client");
        let (port, _) = spawn_server(server.clone());
        server.create_project("Theirs".into()).unwrap();
        client.create_project("Mine".into()).unwrap();

        let answer = connect(&client, port);
        assert_eq!(answer["bootstrapped"], false);
        sync_once(&client).unwrap();
        let mut names = project_names(&client);
        names.sort();
        assert_eq!(names, vec!["Mine".to_string(), "Theirs".to_string()]);
        let mut theirs = project_names(&server);
        theirs.sort();
        assert_eq!(theirs, vec!["Mine".to_string(), "Theirs".to_string()]);
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn a_dead_server_fails_the_round_and_keeps_the_cursors() {
        let (server, server_dir) = temp_store("dead-server");
        let (client, client_dir) = temp_store("dead-client");
        let (port, _) = spawn_server(server.clone());
        server.create_project("Alpha".into()).unwrap();
        connect(&client, port);
        let config = load_config(&client).unwrap().unwrap();

        // A port nothing listens on: the listener is bound, read, and dropped.
        let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut config = config;
        config.url = url(dead);
        save(&client, &config).unwrap();

        let error = sync_once(&client).unwrap_err().to_string();
        assert!(error.contains("Couldn't reach the server"), "{error}");
        let kept = load_config(&client).unwrap().unwrap();
        assert_eq!((kept.push, kept.pull), (config.push, config.pull));

        // And a connect to a dead server fails before it saves anything.
        let (other, other_dir) = temp_store("dead-connect");
        let error = crate::sync::connect(&other, &url(dead), Some("test-token".into())).unwrap_err().to_string();
        assert!(error.contains("Couldn't reach the server"), "{error}");
        assert!(load_config(&other).unwrap().is_none());
        std::fs::remove_dir_all(&other_dir).ok();
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn status_reports_the_config_and_pings() {
        let (server, server_dir) = temp_store("status-server");
        let (client, client_dir) = temp_store("status-client");
        let (port, _) = spawn_server(server.clone());
        server.create_project("Alpha".into()).unwrap();

        let none = status(&client).unwrap();
        assert_eq!(none["connected"], false);

        connect(&client, port);
        let answer = status(&client).unwrap();
        assert_eq!(answer["connected"], true);
        assert_eq!(answer["url"], url(port));
        assert_eq!(answer["token"], "test…");
        assert_eq!(answer["server"]["ok"], true);
        std::fs::remove_dir_all(&server_dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn sync_without_connecting_says_so() {
        let (store, dir) = temp_store("unconnected");
        let error = sync_once(&store).unwrap_err().to_string();
        assert!(error.contains("isn't connected"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn disconnect_forgets_the_server() {
        let (store, dir) = temp_store("sync-disconnect");
        let (port, token) = spawn_server(store.clone());
        crate::sync::connect(&store, &format!("http://127.0.0.1:{port}"), Some(token)).unwrap();
        assert!(load_config(&store).unwrap().is_some());
        disconnect(&store).unwrap();
        assert!(load_config(&store).unwrap().is_none());
        let status = status(&store).unwrap();
        assert_eq!(status["connected"], json!(false));
        // The store's own lines stayed; only the connection went.
        let error = sync_once(&store).unwrap_err().to_string();
        assert!(error.contains("isn't connected"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
