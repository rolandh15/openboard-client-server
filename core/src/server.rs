//! `openboard serve`: the server half of a client–server board.
//!
//! The server owns the authoritative store and exposes it over a small HTTP/1.1 API: the same
//! method dispatch the Windows FFI uses ([`crate::ffi::call`]), the same change feed the S3
//! connector rides (`changes` / `apply`), and the same export the app's backups use (`snapshot`).
//! Clients keep a local [`ProjectStore`] as a cache, replicate through the server, and keep
//! working offline. See `CLIENT_SERVER.md` for the protocol and the replication model.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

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

/// Binds the listener and serves until the process is stopped.
pub fn serve(store: &Arc<ProjectStore>, options: ServeOptions) -> std::io::Result<()> {
    let listener = TcpListener::bind(&options.bind)?;
    eprintln!("openboard serving on http://{}", listener.local_addr()?);
    accept_loop(listener, store.clone(), options.token)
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
    let _ = std::fs::write(&path, &token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    token
}

pub fn token_file(store_path: &Path) -> PathBuf {
    store_path.parent().unwrap_or_else(|| Path::new(".")).join("server.token")
}

pub(crate) fn accept_loop(listener: TcpListener, store: Arc<ProjectStore>, token: String) -> std::io::Result<()> {
    for stream in listener.incoming() {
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
            let _ = accept_loop(listener, store, serving);
        });
        (port, token)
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
}
