//! `openboard serve`: the server half of a client–server board.
//!
//! The server owns the authoritative store and exposes it over a small HTTP/1.1 API: the same
//! method dispatch the Windows FFI uses ([`crate::ffi::call`]), the same change feed the S3
//! connector rides (`changes` / `apply`), and the same export the app's backups use (`snapshot`).
//! Clients keep a local [`ProjectStore`] as a cache, replicate through the server, and keep
//! working offline. See `CLIENT_SERVER.md` for the protocol and the replication model.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::{Value, json};

use crate::error::CoreError;
use crate::model::MAX_ATTACHMENT_BYTES;
use crate::transfer::ImportMode;
use crate::{ProjectStore, attachments, db, ffi};

pub const DEFAULT_BIND: &str = "127.0.0.1:4242";
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = MAX_ATTACHMENT_BYTES as usize + 1024;
const CHANGES_BATCH: u32 = 500;

pub struct ServeOptions {
    pub bind: String,
    pub token: String,
}

/// Binds the listener and serves until the process is stopped. The apps use [`serve_bg`], which
/// runs this on its own thread and can stop it again; the command line keeps the blocking form.
pub fn serve(store: &Arc<ProjectStore>, options: ServeOptions) -> std::io::Result<()> {
    let listener = TcpListener::bind(&options.bind)?;
    eprintln!("openboard serving on http://{}", listener.local_addr()?);
    accept_loop(listener, store.clone(), options.token, None)
}

/// The serve half running inside this process, as the apps' Server settings hold it: one server
/// per process, started and stopped from the UI. [`serve_bg`] registers its handle here, so
/// [`server_running`] and [`server_stop`] find it however the UI reached it.
static SERVER: OnceLock<Mutex<Option<ServeHandle>>> = OnceLock::new();

fn registry() -> &'static Mutex<Option<ServeHandle>> {
    SERVER.get_or_init(|| Mutex::new(None))
}

/// A running server: what to flag, where it listens, and (when the caller started it) the thread
/// to join. The registry's copy owns the thread; the handle [`serve_bg`] hands back is a view.
pub struct ServeHandle {
    shutdown: Arc<AtomicBool>,
    addr: String,
    join: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}

impl ServeHandle {
    /// Flags the stop and pokes the listener so `accept` returns; the loop sees the flag and
    /// ends. Joins the server thread when this handle owns it.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Ok(mut stream) = TcpStream::connect(&self.addr) {
            stream.set_nodelay(true).ok();
            let _ = stream.write_all(b"\n");
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    fn view(&self) -> ServeHandle {
        ServeHandle { shutdown: self.shutdown.clone(), addr: self.addr.clone(), join: None }
    }
}

/// Binds the listener and serves on its own thread. The handle joins the process-wide registry,
/// replacing (and stopping) any server already running here; the returned handle is a view of
/// the registered one, so [`server_stop`] reaches it from anywhere in the process.
pub fn serve_bg(store: &Arc<ProjectStore>, options: ServeOptions) -> std::io::Result<ServeHandle> {
    let listener = TcpListener::bind(&options.bind)?;
    let addr = listener.local_addr()?.to_string();
    eprintln!("openboard serving on http://{addr}");
    let shutdown = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&shutdown);
    let store = Arc::clone(store);
    let join = std::thread::spawn(move || accept_loop(listener, store, options.token, Some(flag)));
    let mut slot = registry().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(mut previous) = slot.take() {
        previous.stop();
    }
    *slot = Some(ServeHandle { shutdown, addr, join: Some(join) });
    Ok(slot.as_ref().expect("just set").view())
}

/// Whether this process is serving.
pub fn server_running() -> bool {
    registry().lock().map(|slot| slot.is_some()).unwrap_or(false)
}

/// The address the registered server bound, when one is running.
pub fn bound_addr() -> Option<String> {
    registry().lock().ok().and_then(|slot| slot.as_ref().map(|handle| handle.addr().to_string()))
}

/// Stops the server running in this process, if any.
pub fn server_stop() {
    let mut slot = registry().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(mut handle) = slot.take() {
        handle.stop();
    }
}

/// The peer name the serve half keeps its saved bind under, in `connector_state` — device-local
/// state like the client's server config, under the serve half's own name.
const SERVE_PEER: &str = "serve";

/// The bind a previous start saved, when there is one, so the UI reopens where it left off.
pub fn load_bind(store: &ProjectStore) -> Result<Option<String>, CoreError> {
    let state = store.connector_state(SERVE_PEER.into())?;
    Ok(state
        .get("bind")
        .and_then(|value| serde_json::from_str::<Value>(value).ok())
        .and_then(|value| value.as_str().map(str::to_string)))
}

/// Remembers the bind for the next start. Connector state values are JSON, like the client's.
pub fn save_bind(store: &ProjectStore, bind: &str) -> Result<(), CoreError> {
    let mut set = HashMap::new();
    set.insert("bind".into(), serde_json::to_string(bind).unwrap_or_else(|_| "\"\"".into()));
    store.set_connector_state(SERVE_PEER.into(), set, Vec::new(), false)?;
    Ok(())
}

/// What the apps' Server settings render: the saved bind, the token, whether this process is
/// serving, the address it bound, and — while it is — a health ping of that address.
pub fn info(store: &ProjectStore) -> Result<Value, CoreError> {
    let bind = load_bind(store)?.unwrap_or_else(|| DEFAULT_BIND.to_string());
    let token = resolve_token(store.path(), None);
    let running = server_running();
    let addr = if running { bound_addr() } else { None };
    let health = match &addr {
        Some(addr) => crate::sync::parse_url(&format!("http://{addr}"))
            .ok()
            .and_then(|url| crate::sync::health(&url, &token).ok())
            .unwrap_or(Value::Null),
        None => Value::Null,
    };
    Ok(json!({ "bind": bind, "token": token, "running": running, "addr": addr, "health": health }))
}

/// The token for a store: `--token`, then `OPENBOARD_SERVER_TOKEN`, then `server.token` beside
/// the store — read if it exists, otherwise generated and written with owner-only permissions.
pub fn resolve_token(store_path: &Path, from_cli: Option<String>) -> String {
    if let Some(token) = from_cli.filter(|token| !token.trim().is_empty()) {
        return token.trim().to_string();
    }
    if let Ok(token) = std::env::var("OPENBOARD_SERVER_TOKEN")
        && !token.trim().is_empty()
    {
        return token.trim().to_string();
    }
    let path = token_file(store_path);
    if let Ok(token) = std::fs::read_to_string(&path)
        && !token.trim().is_empty()
    {
        return token.trim().to_string();
    }
    let token = uuid::Uuid::new_v4().simple().to_string();
    write_token(store_path, &token);
    token
}

/// A fresh token, written over whatever was there — the UI's "regenerate". A server already
/// running keeps the token it started with until it restarts.
pub fn regenerate_token(store_path: &Path) -> String {
    let token = uuid::Uuid::new_v4().simple().to_string();
    write_token(store_path, &token);
    token
}

fn write_token(store_path: &Path, token: &str) {
    let path = token_file(store_path);
    let _ = std::fs::write(&path, token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
}

pub fn token_file(store_path: &Path) -> PathBuf {
    store_path.parent().unwrap_or_else(|| Path::new(".")).join("server.token")
}

pub(crate) fn accept_loop(
    listener: TcpListener,
    store: Arc<ProjectStore>,
    token: String,
    shutdown: Option<Arc<AtomicBool>>,
) -> std::io::Result<()> {
    for stream in listener.incoming() {
        if shutdown.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        match stream {
            Ok(stream) => {
                let store = store.clone();
                let token = token.clone();
                std::thread::spawn(move || {
                    stream.set_nodelay(true).ok();
                    let _ = handle(&store, &token, stream);
                });
            }
            Err(error) => eprintln!("openboard serve: {error}"),
        }
    }
    Ok(())
}

struct Request {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

impl Response {
    fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json".into(),
            body: serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()),
        }
    }

    fn error(status: u16, kind: &str, message: String) -> Self {
        Self::json(status, &json!({ "error": { "kind": kind, "message": message } }))
    }
}

fn handle(store: &Arc<ProjectStore>, token: &str, mut stream: TcpStream) -> std::io::Result<()> {
    let Some(request) = parse_request(&mut stream)? else { return Ok(()) };
    let authorized =
        request.path == "/health" || (!token.is_empty() && bearer(&request.headers).is_some_and(|sent| sent == token));
    let response = if authorized {
        route(store, &request)
    } else {
        Response::error(401, "auth", "Missing or wrong bearer token.".into())
    };
    respond(&mut stream, response)
}

fn bearer(headers: &BTreeMap<String, String>) -> Option<String> {
    headers.get("authorization").map(|value| value.strip_prefix("Bearer ").unwrap_or(value).trim().to_string())
}

fn route(store: &Arc<ProjectStore>, request: &Request) -> Response {
    let path = request.path.trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };
    match (request.method.as_str(), path) {
        ("GET", "/health") => health(store),
        ("POST", "/rpc") => rpc(store, request),
        ("GET", "/changes") => changes(store, request),
        ("POST", "/apply") => apply(store, request),
        ("GET", "/snapshot") => snapshot(store),
        ("POST", "/snapshot") => import_snapshot(store, request),
        ("GET", rest) if rest.starts_with("/attachments/") => attachment_get(store, &rest["/attachments/".len()..]),
        ("PUT", rest) if rest.starts_with("/attachments/") => {
            attachment_put(store, request, &rest["/attachments/".len()..])
        }
        _ => Response::error(404, "not_found", format!("No route for {} {}.", request.method, path)),
    }
}

fn health(store: &Arc<ProjectStore>) -> Response {
    Response::json(
        200,
        &json!({
            "ok": true,
            "device": store.device().unwrap_or_default(),
            "data_version": store.data_version().unwrap_or_default(),
            // The feed's head, so a client bootstrap can start its pull cursor here: the
            // snapshot taken after this answers covers everything up to it.
            "feed": store.latest_change().unwrap_or(0),
        }),
    )
}

fn rpc(store: &Arc<ProjectStore>, request: &Request) -> Response {
    let parsed: Value = match serde_json::from_slice(&request.body) {
        Ok(parsed) => parsed,
        Err(error) => return Response::error(400, "bad_request", format!("Body is not JSON: {error}")),
    };
    let method = parsed.get("method").and_then(Value::as_str).unwrap_or_default();
    if method.is_empty() {
        return Response::error(400, "bad_request", "Missing \"method\".".into());
    }
    let args = parsed.get("args").cloned().unwrap_or_else(|| json!({}));
    let result = ffi::call(store, method, &args);
    if result.get("error").is_some() {
        Response { status: 400, ..Response::json(200, &result) }
    } else {
        Response::json(200, &result)
    }
}

fn changes(store: &Arc<ProjectStore>, request: &Request) -> Response {
    let since = query_i64(request, "since").unwrap_or(0);
    let limit = query_i64(request, "limit").unwrap_or(CHANGES_BATCH as i64).max(1) as u32;
    let skip_device = request.query.get("skip_device").cloned().unwrap_or_default();
    let connector = request.query.get("connector").cloned().unwrap_or_default();
    match store.changes_for(since, limit, &skip_device, &connector) {
        Ok(lines) => {
            let mut body = Vec::new();
            for line in &lines {
                body.extend_from_slice(line.to_string().as_bytes());
                body.push(b'\n');
            }
            Response { status: 200, content_type: "application/x-ndjson".into(), body }
        }
        Err(error) => Response::error(400, "changes", error.to_string()),
    }
}

fn apply(store: &Arc<ProjectStore>, request: &Request) -> Response {
    let lines: Vec<Value> = String::from_utf8_lossy(&request.body)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| Value::String(line.to_string())))
        .collect();
    match store.apply_changes(&lines) {
        Ok(summary) => {
            let mut answer = serde_json::to_value(&summary).unwrap_or_default();
            answer["device"] = json!(store.device().unwrap_or_default());
            Response::json(200, &answer)
        }
        Err(error) => Response::error(400, "apply", error.to_string()),
    }
}

fn snapshot(store: &Arc<ProjectStore>) -> Response {
    match store.export_json() {
        Ok(text) => Response { status: 200, content_type: "application/json".into(), body: text.into_bytes() },
        Err(error) => Response::error(400, "snapshot", error.to_string()),
    }
}

fn import_snapshot(store: &Arc<ProjectStore>, request: &Request) -> Response {
    let text = String::from_utf8_lossy(&request.body).into_owned();
    match store.import_json(text, ImportMode::Replace) {
        Ok(summary) => Response::json(200, &serde_json::to_value(&summary).unwrap_or_default()),
        Err(error) => Response::error(400, "import", error.to_string()),
    }
}

fn attachment_get(store: &Arc<ProjectStore>, key: &str) -> Response {
    let Some(dir) = store.attachments_dir() else {
        return Response::error(400, "attachments", "In-memory stores have no attachments directory.".into());
    };
    let key = key.trim();
    if attachments::validate_storage_key(key).is_err() {
        return Response::error(400, "attachments", format!("'{key}' is not a valid storage key."));
    }
    let path = match attachments::resolve_path(dir, key) {
        Ok(path) => path,
        Err(error) => return Response::error(400, "attachments", error.to_string()),
    };
    match std::fs::read(&path) {
        Ok(bytes) => {
            let content_type = db::attachment_by_storage_key(&store.connection(), key)
                .ok()
                .flatten()
                .map(|attachment| attachment.mime_type)
                .unwrap_or_else(|| "application/octet-stream".into());
            Response { status: 200, content_type, body: bytes }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Response::error(404, "attachments", format!("No file '{key}'."))
        }
        Err(error) => Response::error(400, "attachments", error.to_string()),
    }
}

fn attachment_put(store: &Arc<ProjectStore>, request: &Request, key: &str) -> Response {
    let Some(dir) = store.attachments_dir() else {
        return Response::error(400, "attachments", "In-memory stores have no attachments directory.".into());
    };
    let key = key.trim();
    if attachments::validate_storage_key(key).is_err() {
        return Response::error(400, "attachments", format!("'{key}' is not a valid storage key."));
    }
    if request.body.len() as i64 > MAX_ATTACHMENT_BYTES {
        return Response::error(400, "attachments", "Attachment is larger than the 100 MB limit.".into());
    }
    if let Err(error) = std::fs::create_dir_all(dir) {
        return Response::error(400, "attachments", error.to_string());
    }
    match std::fs::write(dir.join(key), &request.body) {
        Ok(()) => Response::json(200, &json!({ "ok": true, "key": key, "size": request.body.len() })),
        Err(error) => Response::error(400, "attachments", error.to_string()),
    }
}

fn query_i64(request: &Request, name: &str) -> Option<i64> {
    request.query.get(name)?.parse().ok()
}

fn parse_request(stream: &mut TcpStream) -> std::io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query),
        None => (target.clone(), ""),
    };
    let mut headers = BTreeMap::new();
    let mut header_bytes = line.len();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        header_bytes += line.len();
        if header_bytes > MAX_HEADER_BYTES {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_lowercase(), value.trim().to_string());
        }
    }
    let length: usize =
        headers.get("content-length").and_then(|value| value.parse().ok()).unwrap_or(0).min(MAX_BODY_BYTES);
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(Some(Request { method, path, query: parse_query(query), headers, body }))
}

fn parse_query(query: &str) -> BTreeMap<String, String> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn respond(stream: &mut TcpStream, response: Response) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Status",
    };
    write!(
        stream,
        "HTTP/1.1 {} {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        reason,
        reason,
        response.content_type,
        response.body.len()
    )?;
    stream.write_all(&response.body)?;
    stream.flush()
}

// ——— The Mac app's view of the serve half (UniFFI) ———
//
// The Windows app reaches the same functions through `ffi::call`'s dispatch; this bridge gives
// Swift a typed object the way `ConnectorHub` does, with Records where the C surface returns
// JSON values. The registry above is what makes a plain object enough: the server lives in the
// process, not in the bridge.

/// What the Server pane shows: the saved bind, the token, whether this process is serving, the
/// address it bound, and — while it is — a health ping of that address.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerInfo {
    pub bind: String,
    pub token: String,
    pub running: bool,
    pub addr: Option<String>,
    pub health: Option<ServerHealth>,
}

/// The server's `/health`, typed for the pane's status line.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerHealth {
    pub ok: bool,
    pub device: Option<String>,
    pub feed: Option<i64>,
    pub data_version: Option<i64>,
}

/// What `connect` and `status` answer, in one shape: the connect extras (`bootstrapped`,
/// `reconnected`) are `None` on a plain status, and the masked `token` only on a status.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SyncAnswer {
    pub connected: bool,
    pub url: Option<String>,
    pub device: Option<String>,
    pub push: Option<i64>,
    pub pull: Option<i64>,
    pub token: Option<String>,
    pub bootstrapped: Option<bool>,
    pub reconnected: Option<bool>,
    pub server: Option<ServerHealth>,
}

fn server_info_from_value(value: Value) -> ServerInfo {
    ServerInfo {
        bind: value.get("bind").and_then(Value::as_str).unwrap_or(DEFAULT_BIND).to_string(),
        token: value.get("token").and_then(Value::as_str).unwrap_or_default().to_string(),
        running: value.get("running").and_then(Value::as_bool).unwrap_or(false),
        addr: value.get("addr").and_then(Value::as_str).map(str::to_string),
        health: value.get("health").filter(|health| !health.is_null()).map(server_health),
    }
}

fn server_health(value: &Value) -> ServerHealth {
    ServerHealth {
        ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
        device: value.get("device").and_then(Value::as_str).map(str::to_string),
        feed: value.get("feed").and_then(Value::as_i64),
        data_version: value.get("data_version").and_then(Value::as_i64),
    }
}

fn sync_answer_from_value(value: Value) -> SyncAnswer {
    SyncAnswer {
        connected: value.get("connected").and_then(Value::as_bool).unwrap_or(false),
        url: value.get("url").and_then(Value::as_str).map(str::to_string),
        device: value.get("device").and_then(Value::as_str).map(str::to_string),
        push: value.get("push").and_then(Value::as_i64),
        pull: value.get("pull").and_then(Value::as_i64),
        token: value.get("token").and_then(Value::as_str).map(str::to_string),
        bootstrapped: value.get("bootstrapped").and_then(Value::as_bool),
        reconnected: value.get("reconnected").and_then(Value::as_bool),
        server: value.get("server").filter(|server| !server.is_null()).map(server_health),
    }
}

/// The serve and client halves as one object for the Mac app, next to the `ConnectorHub` the
/// connectors ride: start and stop the server, connect to another board's, sync on demand.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct ServerBridge {
    store: Arc<ProjectStore>,
    store_path: PathBuf,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl ServerBridge {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(store: Arc<ProjectStore>, store_path: String) -> Arc<Self> {
        Arc::new(Self { store, store_path: PathBuf::from(store_path) })
    }

    /// What the pane renders: the saved bind, the token, and whether this process is serving.
    pub fn info(&self) -> Result<ServerInfo, CoreError> {
        Ok(server_info_from_value(info(&self.store)?))
    }

    /// Starts the server: the given bind (then the saved one, then the default), a fresh token
    /// when `regenerate`, and the resolved token otherwise. Replaces a server already running.
    pub fn start(
        &self,
        bind: Option<String>,
        token: Option<String>,
        regenerate: Option<bool>,
    ) -> Result<ServerInfo, CoreError> {
        let bind = bind
            .map(|bind| bind.trim().to_string())
            .filter(|bind| !bind.is_empty())
            .or_else(|| load_bind(&self.store).ok().flatten())
            .unwrap_or_else(|| DEFAULT_BIND.to_string());
        if regenerate.unwrap_or(false) {
            regenerate_token(&self.store_path);
        }
        save_bind(&self.store, &bind)?;
        let token = resolve_token(&self.store_path, token);
        self.store.set_actor("server");
        serve_bg(&self.store, ServeOptions { bind, token })
            .map_err(|error| CoreError::Storage { message: format!("openboard serve: {error}") })?;
        self.info()
    }

    /// Stops the server running in this process, if any.
    pub fn stop(&self) -> Result<ServerInfo, CoreError> {
        server_stop();
        self.info()
    }

    /// A fresh token on disk; a running server keeps the old one until it restarts.
    pub fn regenerate_token(&self) -> Result<String, CoreError> {
        Ok(regenerate_token(&self.store_path))
    }

    /// Saves the server and bootstraps an empty store from it, like `openboard connect`.
    pub fn sync_connect(&self, url: String, token: Option<String>) -> Result<SyncAnswer, CoreError> {
        self.store.set_actor("sync");
        Ok(sync_answer_from_value(crate::sync::connect(&self.store, &url, token)?))
    }

    /// The stored config, the two cursors, and a health ping, like `openboard connect` alone.
    pub fn sync_status(&self) -> Result<SyncAnswer, CoreError> {
        Ok(sync_answer_from_value(crate::sync::status(&self.store)?))
    }

    /// One sync round: push this device's lines, pull the rest, like `openboard sync`.
    pub fn sync_now(&self) -> Result<crate::sync::Report, CoreError> {
        self.store.set_actor("sync");
        crate::sync::sync_once(&self.store)
    }

    /// Forgets the server, its token copy, and both cursors. The store's own lines stay.
    pub fn sync_disconnect(&self) -> Result<bool, CoreError> {
        self.store.set_actor("sync");
        crate::sync::disconnect(&self.store)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> (Arc<ProjectStore>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("openboard-server-{}-{}", name, uuid::Uuid::new_v4().simple()));
        let store = ProjectStore::open(dir.join("OpenBoard.sqlite").to_string_lossy().into_owned()).unwrap();
        (store, dir)
    }

    fn spawn(store: Arc<ProjectStore>) -> (u16, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "test-token".to_string();
        let serving = token.clone();
        std::thread::spawn(move || {
            let _ = accept_loop(listener, store, serving, None);
        });
        (port, token)
    }

    /// The registry is one slot per process and the tests run in parallel threads, so the tests
    /// that start or stop a server take this lock in turn.
    static SERVE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn serve_lock() -> std::sync::MutexGuard<'static, ()> {
        SERVE_TEST_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    }

    fn call(port: u16, token: &str, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let split = raw.windows(4).position(|window| window == b"\r\n\r\n").expect("response headers");
        let status = String::from_utf8_lossy(&raw[..split])
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, raw[split + 4..].to_vec())
    }

    fn rpc(port: u16, token: &str, method: &str, args: Value) -> Value {
        let body = serde_json::to_vec(&json!({ "method": method, "args": args })).unwrap();
        let (status, raw) = call(port, token, "POST", "/rpc", &body);
        assert_eq!(status, 200, "rpc {method}: {}", String::from_utf8_lossy(&raw));
        let envelope: Value = serde_json::from_slice(&raw).unwrap();
        assert!(envelope.get("error").is_none(), "rpc {method} failed: {envelope}");
        envelope["ok"].clone()
    }

    fn changes_lines(port: u16, token: &str, query: &str) -> Vec<Value> {
        let path = format!("/changes{query}");
        let (status, raw) = call(port, token, "GET", &path, &[]);
        assert_eq!(status, 200, "changes: {}", String::from_utf8_lossy(&raw));
        String::from_utf8_lossy(&raw)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn post_lines(port: u16, token: &str, path: &str, lines: &[Value]) -> (u16, Value) {
        let mut body = Vec::new();
        for line in lines {
            body.extend_from_slice(serde_json::to_string(line).unwrap().as_bytes());
            body.push(b'\n');
        }
        let (status, raw) = call(port, token, "POST", path, &body);
        (status, serde_json::from_slice(&raw).unwrap())
    }

    #[test]
    fn health_needs_no_token() {
        let (store, dir) = temp_store("health");
        let (port, _) = spawn(store);
        let (status, raw) = call(port, "", "GET", "/health", &[]);
        assert_eq!(status, 200);
        let value: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(value["ok"], true);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn routes_need_a_token() {
        let (store, dir) = temp_store("auth");
        let (port, _) = spawn(store);
        let (status, _) = call(port, "wrong", "GET", "/snapshot", &[]);
        assert_eq!(status, 401);
        let (status, _) = call(port, "test-token", "GET", "/snapshot", &[]);
        assert_eq!(status, 200);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rpc_roundtrip() {
        let (store, dir) = temp_store("rpc");
        let (port, token) = spawn(store);
        rpc(port, &token, "create_project", json!({ "name": "Alpha" }));
        let projects = rpc(port, &token, "projects", json!({ "include_archived": false }));
        let names: Vec<&str> = projects.as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
        assert!(names.contains(&"Alpha"));
        let (status, _) = call(port, &token, "POST", "/rpc", br#"{"method":"nope"}"#);
        assert_eq!(status, 400);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn changes_then_apply_replicates() {
        let (server, dir) = temp_store("server");
        let (client, client_dir) = temp_store("client");
        let (server_port, token) = spawn(server);
        let (client_port, _) = spawn(client);
        rpc(server_port, &token, "create_project", json!({ "name": "Beta" }));
        let lines = changes_lines(server_port, &token, "?since=0");
        assert!(!lines.is_empty());
        let (status, _) = post_lines(client_port, &token, "/apply", &lines);
        assert_eq!(status, 200);
        let projects = rpc(client_port, &token, "projects", json!({ "include_archived": false }));
        let names: Vec<&str> = projects.as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
        assert!(names.contains(&"Beta"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn snapshot_roundtrip() {
        let (server, dir) = temp_store("snap-server");
        let (client, client_dir) = temp_store("snap-client");
        let (server_port, token) = spawn(server);
        let (client_port, _) = spawn(client);
        rpc(server_port, &token, "create_project", json!({ "name": "Gamma" }));
        let (status, raw) = call(server_port, &token, "GET", "/snapshot", &[]);
        assert_eq!(status, 200);
        let (status, answer) = post_lines(client_port, &token, "/snapshot", &[serde_json::from_slice(&raw).unwrap()]);
        assert_eq!(status, 200, "{answer}");
        let projects = rpc(client_port, &token, "projects", json!({ "include_archived": false }));
        let names: Vec<&str> = projects.as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
        assert!(names.contains(&"Gamma"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&client_dir).ok();
    }

    #[test]
    fn attachments_roundtrip() {
        let (store, dir) = temp_store("attachments");
        let (port, token) = spawn(store);
        let key = "0123456789abcdef0123456789abcdef.png";
        let bytes = b"fake-png-bytes".to_vec();
        let (status, _) = call(port, &token, "PUT", &format!("/attachments/{key}"), &bytes);
        assert_eq!(status, 200);
        let (status, raw) = call(port, &token, "GET", &format!("/attachments/{key}"), &[]);
        assert_eq!(status, 200);
        assert_eq!(raw, bytes);
        let (status, _) = call(port, &token, "GET", "/attachments/ffffffffffffffffffffffffffffffff.txt", &[]);
        assert_eq!(status, 404);
        let (status, _) = call(port, &token, "PUT", "/attachments/../../etc/passwd", &bytes);
        assert_eq!(status, 400);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn changes_honours_query_parameters() {
        let (store, dir) = temp_store("changes");
        let (port, token) = spawn(store);
        rpc(port, &token, "create_project", json!({ "name": "Delta" }));
        let all = changes_lines(port, &token, "?since=0");
        assert!(!all.is_empty());
        let last = all.last().unwrap()["seq"].as_i64().unwrap();
        assert!(changes_lines(port, &token, &format!("?since={last}")).is_empty());
        assert!(changes_lines(port, &token, "?since=0&limit=1").len() <= 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn resolve_token_prefers_cli_then_env_then_file() {
        let dir = std::env::temp_dir().join(format!("openboard-token-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("OpenBoard.sqlite");
        std::fs::write(&store_path, b"").unwrap();
        // SAFETY: the tests below are the only writers of this variable, and each runs to
        // completion before the next starts (test threads join before the process moves on).
        unsafe { std::env::remove_var("OPENBOARD_SERVER_TOKEN") };
        assert_eq!(resolve_token(&store_path, Some("from-cli".into())), "from-cli");
        unsafe { std::env::set_var("OPENBOARD_SERVER_TOKEN", "from-env") };
        assert_eq!(resolve_token(&store_path, None), "from-env");
        unsafe { std::env::remove_var("OPENBOARD_SERVER_TOKEN") };
        let generated = resolve_token(&store_path, None);
        assert_eq!(generated.len(), 32);
        assert_eq!(resolve_token(&store_path, None), generated);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn serve_bg_serves_health_and_stops() {
        let _lock = serve_lock();
        let (store, dir) = temp_store("serve-bg");
        let port = free_port();
        serve_bg(&store, ServeOptions { bind: format!("127.0.0.1:{port}"), token: "bg-token".into() }).unwrap();
        assert!(server_running());
        let info = info(&store).unwrap();
        assert_eq!(info["running"], json!(true));
        assert_eq!(info["addr"], json!(format!("127.0.0.1:{port}")));
        assert_eq!(info["health"]["ok"], json!(true));
        assert_eq!(call(port, "bg-token", "GET", "/health", &[]).0, 200);
        // A second start replaces the first; both ports go free once the replacement stops.
        let other = free_port();
        serve_bg(&store, ServeOptions { bind: format!("127.0.0.1:{other}"), token: "bg-token".into() }).unwrap();
        assert_eq!(call(other, "bg-token", "GET", "/health", &[]).0, 200);
        server_stop();
        assert!(!server_running());
        assert!(bound_addr().is_none());
        TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
        TcpListener::bind(format!("127.0.0.1:{other}")).unwrap();
        drop(dir);
    }

    #[test]
    fn bind_and_token_are_remembered() {
        let _lock = serve_lock();
        let (store, dir) = temp_store("serve-bind");
        assert_eq!(load_bind(&store).unwrap(), None);
        save_bind(&store, "0.0.0.0:4242").unwrap();
        assert_eq!(load_bind(&store).unwrap().as_deref(), Some("0.0.0.0:4242"));
        let info = info(&store).unwrap();
        assert_eq!(info["bind"], json!("0.0.0.0:4242"));
        assert_eq!(info["running"], json!(false));
        let token = info["token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 32);
        // The token file appeared beside the store, and resolve reads it back.
        assert_eq!(resolve_token(store.path(), None), token);
        let second = regenerate_token(store.path());
        assert_ne!(second, token);
        assert_eq!(resolve_token(store.path(), None), second);
        drop(dir);
    }

    #[test]
    fn bridge_starts_stops_and_syncs() {
        let _lock = serve_lock();
        let (store, dir) = temp_store("serve-bridge");
        let port = free_port();
        let bridge = ServerBridge::new(store.clone(), dir.join("OpenBoard.sqlite").to_string_lossy().into_owned());
        let started =
            bridge.start(Some(format!("127.0.0.1:{port}")), Some("bridge-token".into()), Some(false)).unwrap();
        assert!(started.running);
        assert_eq!(started.addr.as_deref(), Some(format!("127.0.0.1:{port}").as_str()));
        assert_eq!(started.health.as_ref().map(|health| health.ok), Some(true));
        let url = format!("http://127.0.0.1:{port}");
        let answer = bridge.sync_connect(url.clone(), Some("bridge-token".into())).unwrap();
        assert!(answer.connected);
        let report = bridge.sync_now().unwrap();
        assert!(report.push >= answer.push.unwrap_or(0));
        assert!(report.pull >= answer.pull.unwrap_or(0));
        let status = bridge.sync_status().unwrap();
        assert!(status.connected);
        assert!(status.token.is_some());
        assert!(bridge.sync_disconnect().unwrap());
        assert!(!bridge.sync_status().unwrap().connected);
        assert!(!bridge.stop().unwrap().running);
        drop(dir);
    }

    #[test]
    fn ffi_dispatch_reaches_the_server_and_sync() {
        let _lock = serve_lock();
        let (store, dir) = temp_store("ffi-server");
        let port = free_port();
        let start =
            ffi::call(&store, "server_start", &json!({ "bind": format!("127.0.0.1:{port}"), "token": "ffi-token" }));
        assert_eq!(start["ok"]["running"], json!(true));
        assert_eq!(start["ok"]["bind"], json!(format!("127.0.0.1:{port}")));
        assert_eq!(ffi::call(&store, "server_info", &json!({}))["ok"]["running"], json!(true));
        let connected = ffi::call(
            &store,
            "sync_connect",
            &json!({ "url": format!("http://127.0.0.1:{port}"), "token": "ffi-token" }),
        );
        assert_eq!(connected["ok"]["connected"], json!(true));
        let synced = ffi::call(&store, "sync_now", &json!({}));
        assert!(synced["ok"].get("pushed").is_some());
        assert_eq!(ffi::call(&store, "sync_status", &json!({}))["ok"]["connected"], json!(true));
        assert!(ffi::call(&store, "sync_disconnect", &json!({}))["ok"].as_bool().unwrap());
        assert_eq!(ffi::call(&store, "server_stop", &json!({}))["ok"]["running"], json!(false));
        let token = ffi::call(&store, "server_regenerate_token", &json!({}));
        assert!(token["ok"]["token"].as_str().is_some_and(|token| !token.is_empty()));
        // An unknown method still errors the way it always did.
        let bad = ffi::call(&store, "server_nope", &json!({}));
        assert!(bad["error"]["message"].as_str().unwrap().contains("Unknown store method"));
        drop(dir);
    }
}
