//! Local control API for AI coding agents, off unless the user enables it in Settings.
//! It listens on 127.0.0.1 at a random port and checks every request here (no browser
//! origin, local Host, bearer token). The UI then runs the same store actions as the
//! buttons and answers through `agent_api_respond`. While it runs, the URL and token are
//! in `<devstack>/agent-api.json`.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

const INFO_FILE: &str = "agent-api.json";
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
// Installing a runtime downloads and unpacks an archive: allow several minutes.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// (method, path, action name sent to the UI).
const ROUTES: &[(&str, &str, &str)] = &[
    ("GET", "/status", "status"),
    ("POST", "/install", "install"),
    ("POST", "/services/start", "start"),
    ("POST", "/services/restart", "restart"),
    ("POST", "/import", "import"),
];

struct Running {
    file: PathBuf,
    stop: oneshot::Sender<()>,
}

fn running() -> &'static Mutex<Option<Running>> {
    static RUNNING: OnceLock<Mutex<Option<Running>>> = OnceLock::new();
    RUNNING.get_or_init(|| Mutex::new(None))
}

fn pending() -> &'static Mutex<HashMap<u64, oneshot::Sender<(u16, String)>>> {
    static PENDING: OnceLock<Mutex<HashMap<u64, oneshot::Sender<(u16, String)>>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    /// Bytes up to and including the blank line; the body starts here.
    head_len: usize,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Request line and headers, once `buf` holds the blank line that ends them.
fn parse_head(buf: &[u8]) -> Option<Request> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let text = std::str::from_utf8(&buf[..end]).ok()?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.split('?').next()?.to_string();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Some(Request { method, path, headers, head_len: end + 4 })
}

fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The action for an allowed request, or the HTTP status and reason to refuse it.
/// Browsers always send Origin on cross-site requests, and a DNS-rebinding page sends
/// its own Host, so both are refused before the token is even looked at.
fn check(req: &Request, port: u16, token: &str) -> Result<&'static str, (u16, &'static str)> {
    if req.header("origin").is_some() {
        return Err((403, "browser requests are not allowed"));
    }
    let host = req.header("host").unwrap_or("");
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return Err((403, "Host must be 127.0.0.1:<port>"));
    }
    let given = req.header("authorization").and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    if !same_secret(given, token) {
        return Err((401, "missing or wrong token (see agent-api.json)"));
    }
    ROUTES
        .iter()
        .find(|(m, p, _)| *m == req.method && *p == req.path)
        .map(|(_, _, action)| *action)
        .ok_or((404, "unknown endpoint"))
}

fn error_body(message: &str) -> String {
    json!({ "error": message }).to_string()
}

async fn reply(stream: &mut TcpStream, status: u16, body: String) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

/// Reads one request: `(head, body)`, or the status to answer with.
async fn read_request(stream: &mut TcpStream) -> Result<(Request, Vec<u8>), u16> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head = loop {
        if let Some(head) = parse_head(&buf) {
            break head;
        }
        if buf.len() > MAX_HEAD {
            return Err(431);
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let len: usize = head.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > MAX_BODY {
        return Err(413);
    }
    while buf.len() < head.head_len + len {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body = buf[head.head_len..head.head_len + len].to_vec();
    Ok((head, body))
}

async fn serve(mut stream: TcpStream, app: AppHandle, port: u16, token: String) -> std::io::Result<()> {
    let (req, body) = match tokio::time::timeout(READ_TIMEOUT, read_request(&mut stream)).await {
        Ok(Ok(r)) => r,
        Ok(Err(status)) => return reply(&mut stream, status, error_body("bad request")).await,
        Err(_) => return reply(&mut stream, 408, error_body("request not received in time")).await,
    };
    let action = match check(&req, port, &token) {
        Ok(action) => action,
        Err((status, reason)) => return reply(&mut stream, status, error_body(reason)).await,
    };
    let args = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) if v.is_object() => v,
            _ => return reply(&mut stream, 400, error_body("body must be a JSON object")).await,
        }
    };

    if action == "import" {
        // The confirmation dialog must be in front of the user.
        crate::show_main_window(&app);
    }
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = oneshot::channel();
    pending().lock().unwrap().insert(id, tx);
    if app.emit("agent-request", json!({ "id": id, "action": action, "args": args })).is_err() {
        pending().lock().unwrap().remove(&id);
        return reply(&mut stream, 503, error_body("DevStack window is not ready")).await;
    }
    let (status, body) = match tokio::time::timeout(ANSWER_TIMEOUT, rx).await {
        Ok(Ok(answer)) => answer,
        _ => {
            pending().lock().unwrap().remove(&id);
            (504, error_body("DevStack did not answer in time"))
        }
    };
    reply(&mut stream, status, body).await
}

/// Starts the API (restarting it if it runs) and writes `agent-api.json`. Returns the URL.
#[tauri::command]
pub async fn agent_api_start(app: AppHandle, dir: String, token: String) -> Result<String, String> {
    if token.len() < 32 {
        return Err("token too short".into());
    }
    agent_api_stop();
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let url = format!("http://127.0.0.1:{port}");
    let file = PathBuf::from(dir).join(INFO_FILE);
    let info = json!({ "url": url, "token": token });
    std::fs::write(&file, format!("{:#}\n", info)).map_err(|e| format!("Cannot write {}: {e}", file.display()))?;

    let (stop, mut stopped) = oneshot::channel();
    *running().lock().unwrap() = Some(Running { file, stop });
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                accepted = listener.accept() => {
                    if let Ok((stream, _)) = accepted {
                        let (app, token) = (app.clone(), token.clone());
                        tauri::async_runtime::spawn(async move {
                            let _ = serve(stream, app, port, token).await;
                        });
                    }
                }
            }
        }
    });
    Ok(url)
}

/// Stops the API and removes `agent-api.json`. Also called on every app exit.
#[tauri::command]
pub fn agent_api_stop() {
    if let Some(r) = running().lock().unwrap().take() {
        let _ = r.stop.send(());
        let _ = std::fs::remove_file(r.file);
    }
}

/// The UI's answer to request `id`.
#[tauri::command]
pub fn agent_api_respond(id: u64, status: u16, body: Value) {
    if let Some(tx) = pending().lock().unwrap().remove(&id) {
        let _ = tx.send((status, body.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn req(raw: &str) -> Request {
        parse_head(raw.as_bytes()).expect("complete head")
    }

    #[test]
    fn parses_head_and_body_offset() {
        assert!(parse_head(b"GET /status HTTP/1.1\r\nHost: x").is_none());
        let raw = "POST /install?x=1 HTTP/1.1\r\nHost: 127.0.0.1:5000\r\nContent-Length: 2\r\n\r\n{}";
        let r = req(raw);
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/install"));
        assert_eq!(r.header("content-length"), Some("2"));
        assert_eq!(&raw[r.head_len..], "{}");
    }

    #[test]
    fn accepts_local_request_with_token() {
        let r = req(&format!("GET /status HTTP/1.1\r\nHost: 127.0.0.1:5000\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"));
        assert_eq!(check(&r, 5000, TOKEN), Ok("status"));
        let r = req(&format!("POST /import HTTP/1.1\r\nHost: localhost:5000\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"));
        assert_eq!(check(&r, 5000, TOKEN), Ok("import"));
    }

    #[test]
    fn refuses_browser_foreign_host_bad_token_and_unknown_path() {
        let ok = format!("Host: 127.0.0.1:5000\r\nAuthorization: Bearer {TOKEN}");
        let browser = req(&format!("POST /install HTTP/1.1\r\n{ok}\r\nOrigin: https://evil.example\r\n\r\n"));
        assert_eq!(check(&browser, 5000, TOKEN).unwrap_err().0, 403);
        let rebound = req(&format!("GET /status HTTP/1.1\r\nHost: evil.example:5000\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"));
        assert_eq!(check(&rebound, 5000, TOKEN).unwrap_err().0, 403);
        let wrong = req("GET /status HTTP/1.1\r\nHost: 127.0.0.1:5000\r\nAuthorization: Bearer nope\r\n\r\n");
        assert_eq!(check(&wrong, 5000, TOKEN).unwrap_err().0, 401);
        let missing = req("GET /status HTTP/1.1\r\nHost: 127.0.0.1:5000\r\n\r\n");
        assert_eq!(check(&missing, 5000, TOKEN).unwrap_err().0, 401);
        let unknown = req(&format!("POST /exec HTTP/1.1\r\n{ok}\r\n\r\n"));
        assert_eq!(check(&unknown, 5000, TOKEN).unwrap_err().0, 404);
        let wrong_method = req(&format!("GET /install HTTP/1.1\r\n{ok}\r\n\r\n"));
        assert_eq!(check(&wrong_method, 5000, TOKEN).unwrap_err().0, 404);
    }
}
