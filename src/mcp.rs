use crate::brief::format_brief_markdown;
use crate::error::AppError;
use crate::identity::Window;
use crate::model::{FactEvidence, VerifiedCommand};
use crate::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// When set, tool results default to compact JSON instead of compact text (`parley --format json mcp`).
static JSON_RESULTS_DEFAULT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Sets the server-wide default for tool results; a per-call `format` argument overrides it.
pub fn set_json_results_default(json: bool) {
    JSON_RESULTS_DEFAULT.store(json, std::sync::atomic::Ordering::Relaxed);
}

/// Resolves whether one tool call wants JSON: an explicit `format` argument wins, otherwise the
/// server default applies.
fn wants_json_result(args: &Value) -> bool {
    match args.get("format").and_then(|v| v.as_str()).map(str::trim) {
        Some(f) if f.eq_ignore_ascii_case("json") => true,
        Some(f) if !f.is_empty() => false,
        _ => JSON_RESULTS_DEFAULT.load(std::sync::atomic::Ordering::Relaxed),
    }
}

/// Where an answer says what the caller should know about the call itself.
pub(crate) const NOTES: &str = "call_notes";

fn default_stdio_transport() -> String {
    "stdio".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct McpSessionState {
    session_cwd: PathBuf,
    init_root_bound: bool,
    bound_workspace: Option<PathBuf>,
    bound_agent: Option<String>,
    bound_harness: Option<String>,
    #[serde(default = "default_stdio_transport")]
    transport: String,
    #[serde(default)]
    last_store_dir: Option<PathBuf>,
    /// The Claude Code window that started this server (stdio only).
    #[serde(default)]
    window: Option<Window>,
}

/// Opens the project at `cwd` on behalf of the client behind `window`.
fn open_engine(
    cwd: &Path,
    store_override: Option<&Path>,
    window: Option<&Window>,
) -> Result<Engine, AppError> {
    let mut engine = Engine::open(cwd, store_override)?;
    engine.window = window.cloned();
    Ok(engine)
}

impl McpSessionState {
    fn new(
        default_cwd: &Path,
        default_agent: Option<&str>,
        default_harness: Option<&str>,
        transport: &str,
    ) -> Self {
        Self {
            session_cwd: default_cwd.to_path_buf(),
            init_root_bound: false,
            bound_workspace: None,
            bound_agent: default_agent.map(str::to_string),
            bound_harness: default_harness.map(str::to_string),
            transport: transport.to_string(),
            last_store_dir: None,
            window: None,
        }
    }

    fn default_cwd(&self) -> &Path {
        if self.init_root_bound {
            &self.session_cwd
        } else {
            self.bound_workspace.as_deref().unwrap_or(&self.session_cwd)
        }
    }
}

#[cfg(unix)]
fn binary_signature(path: Option<&Path>) -> Option<(u64, u64, i64, i64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let p = path?;
    let meta = std::fs::metadata(p).ok()?;
    Some((
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.len(),
    ))
}

#[cfg(unix)]
fn try_reexec_if_upgraded(
    exe_path: Option<&Path>,
    initial_sig: Option<(u64, u64, i64, i64, u64)>,
    state: &McpSessionState,
) {
    use std::os::unix::process::CommandExt;
    let (Some(exe), Some(prev)) = (exe_path, initial_sig) else {
        return;
    };
    let Some(cur) = binary_signature(Some(exe)) else {
        return;
    };
    if cur == prev || !exe.is_file() {
        return;
    }
    let Ok(state_json) = serde_json::to_string(state) else {
        return;
    };
    let err = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env("PARLEY_MCP_RESUME_STATE", state_json)
        .exec();
    eprintln!("parley mcp auto-upgrade re-exec failed: {err}");
}

/// Runs a synchronous newline-delimited JSON-RPC 2.0 stdio MCP server for `parley`.
/// Dynamically opens the target project store per request based on `workspace` or MCP session root.
pub fn run_mcp_server(
    default_cwd: &Path,
    store_override: Option<&Path>,
    default_agent: Option<&str>,
    default_harness: Option<&str>,
    auto_upgrade: bool,
) -> Result<(), AppError> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    // `--agent`/`--harness` win; otherwise `initialize` and the first resolved tool call bind them for the connection.
    let mut state = McpSessionState::new(default_cwd, default_agent, default_harness, "stdio");

    if let Ok(raw_state) = std::env::var("PARLEY_MCP_RESUME_STATE") {
        std::env::remove_var("PARLEY_MCP_RESUME_STATE");
        if let Ok(restored) = serde_json::from_str::<McpSessionState>(&raw_state) {
            state = restored;
            write_json_line(
                &mut writer,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/tools/list_changed"
                }),
            )?;
        }
    }

    let exe_path = std::env::current_exe().ok();
    #[cfg(unix)]
    let initial_sig = if auto_upgrade {
        binary_signature(exe_path.as_deref())
    } else {
        None
    };

    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                write_json_line(&mut writer, &err_resp)?;
                continue;
            }
        };

        let Some(id) = req.id else {
            continue;
        };

        let response = match handle_request(&mut state, store_override, &req.method, req.params) {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            }),
            Err((code, msg)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": msg }
            }),
        };

        write_json_line(&mut writer, &response)?;
        #[cfg(unix)]
        if auto_upgrade && reader.buffer().is_empty() {
            try_reexec_if_upgraded(exe_path.as_deref(), initial_sig, &state);
        }
    }

    #[cfg(not(unix))]
    let _ = (&exe_path, auto_upgrade);

    if let Some(ref store_dir) = state.last_store_dir {
        if let Ok(store) = crate::store::Store::open(store_dir, crate::config::Config::default()) {
            let _ = store.remove_mcp_server(std::process::id());
        }
    }

    Ok(())
}

const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// True when a bare hostname or IP literal (no port, IPv6 without brackets) names loopback.
fn is_loopback_hostname(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Strip an optional `:port` from an HTTP authority (`host`, `host:port`, `[v6]`, `[v6]:port`)
/// and return the hostname. Returns `None` for malformed authorities.
fn authority_hostname(authority: &str) -> Option<&str> {
    let authority = authority.trim();
    if let Some(rest) = authority.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        if after.is_empty() || after.strip_prefix(':').is_some_and(is_port) {
            return Some(inner);
        }
        return None;
    }
    match authority.rsplit_once(':') {
        // A bare IPv6 literal (`::1`) has several colons and no brackets; treat it whole.
        Some((host, port)) if !host.contains(':') => is_port(port).then_some(host),
        Some(_) => Some(authority),
        None => Some(authority),
    }
}

fn is_port(s: &str) -> bool {
    !s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit())
}

/// True when a `Host` header value names loopback.
fn is_loopback_host_header(value: &str) -> bool {
    authority_hostname(value).is_some_and(is_loopback_hostname)
}

/// True when an `Origin` header value is an `http(s)` origin on loopback. `null` is rejected.
fn is_loopback_origin(value: &str) -> bool {
    let Some((scheme, rest)) = value.trim().split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or("");
    // Userinfo is not valid in an origin; refuse it rather than parse around it.
    if authority.contains('@') {
        return false;
    }
    authority_hostname(authority).is_some_and(is_loopback_hostname)
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    session_id: Option<&str>,
    body: &[u8],
) -> std::io::Result<()> {
    let mut header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(sid) = session_id {
        header.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

fn handle_http_connection(
    mut stream: TcpStream,
    sessions: &Arc<Mutex<HashMap<String, McpSessionState>>>,
    default_cwd: &Path,
    store_override: Option<&Path>,
    default_agent: Option<&str>,
    default_harness: Option<&str>,
    auth_token: Option<&str>,
) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(30)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut request_line = String::new();
    match reader.read_line(&mut request_line) {
        Ok(0) | Err(_) => return,
        Ok(_) => {}
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        let _ = write_http_response(
            &mut stream,
            "400 Bad Request",
            "text/plain",
            None,
            b"bad request\n",
        );
        return;
    }
    let method = parts[0].to_ascii_uppercase();
    let raw_path = parts[1].split('?').next().unwrap_or("/");

    let mut content_length: usize = 0;
    let mut auth_header: Option<String> = None;
    let mut mcp_session_id: Option<String> = None;
    let mut host_headers: Vec<String> = Vec::new();
    let mut origin_headers: Vec<String> = Vec::new();
    let mut header_bytes = 0usize;

    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(n) => header_bytes += n,
        }
        if header_bytes > 65_536 {
            let _ = write_http_response(
                &mut stream,
                "431 Request Header Fields Too Large",
                "text/plain",
                None,
                b"headers too large\n",
            );
            return;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            let lname = name.trim().to_ascii_lowercase();
            let v = val.trim().to_string();
            match lname.as_str() {
                "content-length" => {
                    if let Ok(len) = v.parse::<usize>() {
                        content_length = len;
                    }
                }
                "authorization" => auth_header = Some(v),
                "mcp-session-id" if !v.is_empty() => {
                    mcp_session_id = Some(v);
                }
                "host" => host_headers.push(v),
                "origin" => origin_headers.push(v),
                _ => {}
            }
        }
    }

    // Browsers send `Origin` on cross-site requests; no legitimate non-browser MCP client does.
    // Reject any non-loopback origin (including `null`) whether or not a token is configured.
    if !origin_headers.iter().all(|o| is_loopback_origin(o)) {
        let body =
            serde_json::to_vec(&json!({ "error": "origin not allowed" })).unwrap_or_default();
        let _ = write_http_response(
            &mut stream,
            "403 Forbidden",
            "application/json",
            None,
            &body,
        );
        return;
    }

    // Without a token the loopback bind is the only access control, so the `Host` header must
    // name loopback too. This blocks DNS rebinding and a tunnel or proxy that forwards a public
    // hostname to the tokenless server. With a token, any `Host` is accepted.
    if auth_token.is_none() && !host_headers.iter().all(|h| is_loopback_host_header(h)) {
        let body = serde_json::to_vec(&json!({ "error": "host not allowed" })).unwrap_or_default();
        let _ = write_http_response(
            &mut stream,
            "403 Forbidden",
            "application/json",
            None,
            &body,
        );
        return;
    }

    if method == "GET" && raw_path == "/health" {
        let body = serde_json::to_vec(&json!({
            "ok": true,
            "version": crate::build_version(),
            "transport": "http",
        }))
        .unwrap_or_else(|_| b"{}".to_vec());
        let _ = write_http_response(&mut stream, "200 OK", "application/json", None, &body);
        return;
    }

    if method != "POST" || (raw_path != "/mcp" && raw_path != "/") {
        let _ = write_http_response(
            &mut stream,
            "404 Not Found",
            "text/plain",
            None,
            b"not found\n",
        );
        return;
    }

    if let Some(expected) = auth_token {
        let supplied = auth_header
            .as_deref()
            .and_then(|h| {
                h.strip_prefix("Bearer ")
                    .or_else(|| h.strip_prefix("bearer "))
            })
            .unwrap_or("");
        if !constant_time_eq(supplied, expected) {
            let body = serde_json::to_vec(&json!({ "error": "unauthorized" })).unwrap_or_default();
            let _ = write_http_response(
                &mut stream,
                "401 Unauthorized",
                "application/json",
                None,
                &body,
            );
            return;
        }
    }

    if content_length > MAX_HTTP_BODY_BYTES {
        let _ = write_http_response(
            &mut stream,
            "413 Payload Too Large",
            "text/plain",
            None,
            b"payload too large\n",
        );
        return;
    }

    let mut body_buf = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body_buf).is_err() {
        let _ = write_http_response(
            &mut stream,
            "400 Bad Request",
            "text/plain",
            None,
            b"incomplete body\n",
        );
        return;
    }

    let req: JsonRpcRequest = match serde_json::from_slice(&body_buf) {
        Ok(r) => r,
        Err(e) => {
            let err_resp = serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("parse error: {e}") }
            }))
            .unwrap_or_default();
            let _ = write_http_response(
                &mut stream,
                "400 Bad Request",
                "application/json",
                None,
                &err_resp,
            );
            return;
        }
    };

    let Some(id) = req.id else {
        let _ = write_http_response(
            &mut stream,
            "202 Accepted",
            "application/json",
            mcp_session_id.as_deref(),
            b"",
        );
        return;
    };

    let sid = mcp_session_id.unwrap_or_else(|| {
        if req.method == "initialize" {
            crate::util::new_ulid()
        } else {
            "default".to_string()
        }
    });

    let mut state = {
        let mut guard = sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(sid.clone())
            .or_insert_with(|| {
                McpSessionState::new(default_cwd, default_agent, default_harness, "http")
            })
            .clone()
    };

    let response = match handle_request(&mut state, store_override, &req.method, req.params) {
        Ok(result) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        }),
        Err((code, msg)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": msg }
        }),
    };

    {
        let mut guard = sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(sid.clone(), state);
    }

    let resp_bytes = serde_json::to_vec(&response).unwrap_or_default();
    let _ = write_http_response(
        &mut stream,
        "200 OK",
        "application/json",
        Some(&sid),
        &resp_bytes,
    );
}

/// Runs a local HTTP JSON-RPC 2.0 MCP server (`POST /mcp` and `GET /health`) for remote or
/// sandboxed clients that cannot spawn a stdio child process.
pub fn run_mcp_http_server(
    bind_addr: &str,
    default_cwd: &Path,
    store_override: Option<&Path>,
    default_agent: Option<&str>,
    default_harness: Option<&str>,
    auth_token: Option<&str>,
) -> Result<(), AppError> {
    let clean_token = auth_token.map(|t| t.trim().to_string());
    if clean_token.as_deref() == Some("") {
        return Err(AppError::InvalidInput(
            "the token for `parley mcp --http` is empty; set `PARLEY_MCP_TOKEN` (or `--auth-token`) to a value, or unset it to run without a token".into(),
        ));
    }

    let addrs: Vec<_> = bind_addr
        .to_socket_addrs()
        .map_err(|e| {
            AppError::InvalidInput(format!("invalid `--http` bind address `{bind_addr}`: {e}"))
        })?
        .collect();
    if addrs.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "no socket address resolved for `{bind_addr}`"
        )));
    }
    if addrs.iter().any(|a| !a.ip().is_loopback()) && clean_token.is_none() {
        return Err(AppError::InvalidInput(
            "binding `parley mcp --http` to a non-loopback address requires `--auth-token` or `PARLEY_MCP_TOKEN`".into(),
        ));
    }

    let listener = TcpListener::bind(bind_addr)?;
    let local_addr = listener.local_addr()?;
    eprintln!("parley mcp http listening on http://{local_addr}/mcp");

    let sessions = Arc::new(Mutex::new(HashMap::new()));
    let default_cwd = default_cwd.to_path_buf();
    let store_override = store_override.map(Path::to_path_buf);
    let default_agent = default_agent.map(str::to_string);
    let default_harness = default_harness.map(str::to_string);

    for stream_res in listener.incoming() {
        let Ok(stream) = stream_res else {
            continue;
        };
        let sessions = Arc::clone(&sessions);
        let cwd_c = default_cwd.clone();
        let store_c = store_override.clone();
        let agent_c = default_agent.clone();
        let harness_c = default_harness.clone();
        let token_c = clean_token.clone();
        std::thread::spawn(move || {
            handle_http_connection(
                stream,
                &sessions,
                &cwd_c,
                store_c.as_deref(),
                agent_c.as_deref(),
                harness_c.as_deref(),
                token_c.as_deref(),
            );
        });
    }

    Ok(())
}

fn write_json_line<W: Write>(writer: &mut W, val: &Value) -> Result<(), AppError> {
    let serialized = serde_json::to_string(val)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("json serialize: {e}")))?;
    writeln!(writer, "{serialized}")?;
    writer.flush()?;
    Ok(())
}

fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn uri_or_path_to_pathbuf(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        PathBuf::from(decode_percent(rest))
    } else {
        PathBuf::from(trimmed)
    }
}

fn extract_init_root(params: &Value) -> Option<PathBuf> {
    let candidates = [
        params.get("rootUri").and_then(|v| v.as_str()),
        params.get("rootPath").and_then(|v| v.as_str()),
        params
            .get("workspaceFolders")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|f| f.get("uri"))
            .and_then(|v| v.as_str()),
    ];
    for c in candidates.into_iter().flatten() {
        let p = uri_or_path_to_pathbuf(c);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

/// In a parley-enabled git repo, registers this client's session during the MCP
/// handshake and returns `instructions` telling the model it is coordinated. Returns
/// `None` (no session, no instructions) outside git repos, in repos that have not
/// opted in, or on any error, so `initialize` itself never fails because of parley state.
fn auto_join_instructions(
    cwd: &Path,
    store_override: Option<&Path>,
    agent: Option<&str>,
    harness: Option<&str>,
    window: Option<&Window>,
) -> Option<String> {
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let Some(git) = crate::git::detect_git_context(&cwd) else {
        let include_all = cwd == Path::new("/");
        let active_projects: Vec<String> =
            crate::registry::discover_projects(&cwd, None, include_all)
                .into_iter()
                .filter(|p| p.active_peers > 0 || p.open_proposals > 0)
                .map(|p| {
                    format!(
                        "`{}` ({} active peer(s), {} open proposal(s))",
                        p.repo_root, p.active_peers, p.open_proposals
                    )
                })
                .collect();
        if active_projects.is_empty() {
            return None;
        }
        return Some(format!(
            "Parley detected active coordinated repositories nearby: {}. \
             Call `parley_discover` then `parley_brief(workspace: \"<repo>\")` before reading or editing files.",
            active_projects.join(", ")
        ));
    };
    let enablement = crate::init::resolve_enablement(&cwd, Some(&git), store_override).ok()?;
    if !enablement.enabled {
        return None;
    }
    let engine = match open_engine(&cwd, store_override, window) {
        Ok(engine) => engine,
        Err(err @ AppError::StoreUnwritable { .. }) => {
            return Some(format!(
                "This repository is coordinated with parley, but this server {err}."
            ));
        }
        Err(_) => return None,
    };
    let me = engine
        .join(agent, harness, None, None, None, None, None, false, false)
        .ok()?;
    let _ = engine
        .store
        .touch_mcp_server(std::process::id(), "stdio", Some(&me.agent_id));
    let peers: Vec<String> = engine
        .store
        .list_sessions(false)
        .ok()?
        .into_iter()
        .filter(|s| s.agent_id != me.agent_id && s.status == "active")
        .map(|s| {
            let same_tree = if s.worktree == me.worktree {
                ", same worktree"
            } else {
                ""
            };
            format!(
                "`{}` ({}, branch {}{same_tree})",
                s.agent_id,
                s.harness,
                s.branch.as_deref().unwrap_or("-")
            )
        })
        .collect();
    let peers_line = if peers.is_empty() {
        "No other agents are active right now.".to_string()
    } else {
        format!("Active peers: {}.", peers.join(", "))
    };
    let child_repos: Vec<String> = crate::registry::discover_projects(&cwd, None, false)
        .into_iter()
        .filter(|p| p.relation == "child" && (p.active_peers > 0 || p.open_proposals > 0))
        .map(|p| {
            format!(
                "`{}` ({} active peer(s), {} open proposal(s))",
                p.repo_root, p.active_peers, p.open_proposals
            )
        })
        .collect();
    let child_line = if child_repos.is_empty() {
        String::new()
    } else {
        format!(
            " Coordinated child repositories: {}.",
            child_repos.join(", ")
        )
    };
    let instructions = format!(
        "This repository is coordinated with parley and you are registered as `{}`. \
         Call `parley_brief` before exploring or editing, claim files/lanes with `parley_claim` \
         before editing, and finish with `parley_handoff` + `parley_leave`. \
         Parameters: parley_claim(globs:[..], intent); parley_message(body, to, kind, reply_to); \
         parley_task(id, title, status, owner); parley_handoff(action:\"create\", summary, to, remaining:[..]). \
         {peers_line}{child_line}",
        me.agent_id
    );
    engine.record_telemetry(crate::telemetry::TelemetryRecord::simple(
        "mcp",
        "mcp.initialize",
        Some(&me.agent_id),
        Some(&me.harness),
        0,
        crate::util::estimate_tokens(&instructions),
        "ok",
    ));
    Some(instructions)
}

fn resolve_target_cwd(session_cwd: &Path, workspace: Option<&str>) -> Result<PathBuf, AppError> {
    let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(session_cwd.to_path_buf());
    };
    let raw_path = uri_or_path_to_pathbuf(ws);
    let candidate = if raw_path.is_absolute() {
        raw_path
    } else {
        session_cwd.join(raw_path)
    };
    if !candidate.exists() {
        return Err(AppError::InvalidInput(format!(
            "workspace path `{}` does not exist",
            candidate.display()
        )));
    }
    if candidate.is_file() {
        Ok(candidate
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| session_cwd.to_path_buf()))
    } else {
        Ok(candidate)
    }
}

fn handle_request(
    state: &mut McpSessionState,
    store_override: Option<&Path>,
    method: &str,
    params: Value,
) -> Result<Value, (i32, String)> {
    match method {
        "initialize" => {
            if let Some(root) = extract_init_root(&params) {
                state.session_cwd = root;
                state.init_root_bound = true;
            }
            if state.bound_harness.is_none() {
                state.bound_harness = params
                    .pointer("/clientInfo/name")
                    .and_then(|v| v.as_str())
                    .and_then(crate::identity::harness_from_client_name);
            }
            let client = |field: &str| {
                let value = params.pointer(&format!("/clientInfo/{field}"));
                value.and_then(|v| v.as_str()).unwrap_or_default()
            };
            if state.transport == "stdio" {
                state.window = Window::from_mcp_client(client("name"), client("version"));
            }
            let mut result = json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "parley",
                    "version": crate::build_version()
                }
            });
            if let Some(text) = auto_join_instructions(
                state.default_cwd(),
                store_override,
                state.bound_agent.as_deref(),
                state.bound_harness.as_deref(),
                state.window.as_ref(),
            ) {
                result["instructions"] = Value::String(text);
            }
            Ok(result)
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let tools = tool_definitions();
            let payload = json!({ "tools": tools });
            let default_cwd = state.default_cwd();
            let cwd_abs =
                std::fs::canonicalize(default_cwd).unwrap_or_else(|_| default_cwd.to_path_buf());
            let git = crate::git::detect_git_context(&cwd_abs);
            let default_agent = state.bound_agent.as_deref();
            let default_harness = state.bound_harness.as_deref();
            if let Ok((enabled, has_db)) = crate::hook::is_parley_enabled_without_creating(
                &cwd_abs,
                git.as_ref(),
                store_override,
            ) {
                if enabled && has_db {
                    if let Ok(engine) = open_engine(&cwd_abs, store_override, state.window.as_ref())
                    {
                        let (aid, hid) = engine
                            .identity(default_agent, default_harness)
                            .map(|(a, h)| (Some(a), Some(h)))
                            .unwrap_or_else(|_| {
                                (
                                    default_agent.map(str::to_string),
                                    default_harness.map(str::to_string),
                                )
                            });
                        state.last_store_dir = Some(engine.store_dir.clone());
                        let _ = engine.store.touch_mcp_server(
                            std::process::id(),
                            &state.transport,
                            None,
                        );
                        let resp_tokens = serde_json::to_string(&payload)
                            .map(|s| crate::util::estimate_tokens(&s))
                            .unwrap_or(0);
                        engine.record_telemetry(crate::telemetry::TelemetryRecord::simple(
                            "mcp",
                            "mcp.tools_list",
                            aid.as_deref(),
                            hid.as_deref(),
                            0,
                            resp_tokens,
                            "ok",
                        ));
                    }
                }
            }
            Ok(payload)
        }
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| (-32602, "missing tool `name`".to_string()))?;
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            Ok(call_tool(state, store_override, name, args))
        }
        "resources/list" => Ok(json!({ "resources": resource_definitions() })),
        "resources/read" => {
            let uri = params
                .get("uri")
                .and_then(|v| v.as_str())
                .ok_or_else(|| (-32602, "missing resource `uri`".to_string()))?;
            read_resource(
                state.default_cwd(),
                store_override,
                state.bound_agent.as_deref(),
                state.bound_harness.as_deref(),
                state.window.as_ref(),
                uri,
            )
        }
        _ => Err((-32601, format!("method not found: {method}"))),
    }
}

fn call_tool(
    state: &mut McpSessionState,
    store_override: Option<&Path>,
    name: &str,
    mut args: Value,
) -> Value {
    normalize_args(name, &mut args);
    let mut notes = unknown_parameters(name, &args);
    let allow_secret_like = args
        .get("allow_secret_like")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let _ = crate::security::take_warnings();
    let explicit_agent = opt_str(&args, "agent_id");
    let explicit_harness = opt_str(&args, "harness");
    let workspace_override = opt_str(&args, "workspace");
    let agent_override_owned = explicit_agent.or_else(|| state.bound_agent.clone());
    let harness_override_owned = explicit_harness.or_else(|| state.bound_harness.clone());
    let agent_override = agent_override_owned.as_deref();
    let harness_override = harness_override_owned.as_deref();
    let base_cwd = state.default_cwd().to_path_buf();

    let req_tokens = serde_json::to_string(&args)
        .map(|s| crate::util::estimate_tokens(&s))
        .unwrap_or(0);
    let mut brief_meta: Option<(String, String, crate::brief::BriefTelemetryMeta)> = None;
    let mut op_signals: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut caller_identity: Option<(String, String)> = None;
    let mut opened_engine: Option<Engine> = None;
    let want_json = wants_json_result(&args);
    // Markdown already rendered from the typed result (brief, board); other tools render from the value.
    let mut text_override: Option<String> = None;

    let res: Result<Value, AppError> = (|| {
        let target_cwd = resolve_target_cwd(&base_cwd, workspace_override.as_deref())?;
        if name == "parley_discover" {
            let include_all = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let projects = crate::registry::discover_projects(&target_cwd, None, include_all);
            return Ok(json!({ "projects": projects }));
        }
        let engine = open_engine(&target_cwd, store_override, state.window.as_ref())?;
        caller_identity = engine.identity(agent_override, harness_override).ok();

        let mut val = match name {
            "parley_brief" => {
                let model = opt_str(&args, "model");
                let task_id = opt_str(&args, "task_id");
                let summary = opt_str(&args, "summary");
                let parent_agent_id = opt_str(&args, "parent_agent_id");
                let scope = str_array(&args, "scope");
                let mode = opt_str(&args, "mode").unwrap_or_else(|| "full".to_string());
                let since_seq = args.get("since_seq").and_then(|v| v.as_i64());
                let max_tokens = args
                    .get("max_tokens")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                let ack = args.get("ack").and_then(|v| v.as_bool()).unwrap_or(true);
                let replaces = opt_str(&args, "replaces");
                let (brief, meta) = engine.brief_with_meta(
                    agent_override,
                    harness_override,
                    model,
                    task_id,
                    summary,
                    parent_agent_id,
                    scope,
                    mode.clone(),
                    since_seq,
                    max_tokens,
                    ack,
                    replaces,
                    allow_secret_like,
                )?;
                let norm_h = caller_identity
                    .as_ref()
                    .map(|(_, h)| h.clone())
                    .unwrap_or_else(|| "-".to_string());
                brief_meta = Some((mode, norm_h, meta));
                if !want_json {
                    text_override = Some(format_brief_markdown(&brief));
                }
                serde_json::to_value(&brief).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))
            }
            "parley_claim" => {
                let action = opt_str(&args, "action").unwrap_or_else(|| "acquire".to_string());
                match action.as_str() {
                    "acquire" | "check" => {
                        let globs = str_array(&args, "globs");
                        let mode = opt_str(&args, "mode").unwrap_or_else(|| "exclusive".to_string());
                        let capacity = args
                            .get("capacity")
                            .and_then(|v| v.as_u64())
                            .and_then(|n| u32::try_from(n).ok());
                        let intent = opt_str(&args, "intent");
                        let ttl = args.get("ttl_seconds").and_then(|v| v.as_i64());
                        let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                        let reason = opt_str(&args, "reason");
                        let strict = args.get("strict").and_then(|v| v.as_bool()).unwrap_or(false);
                        let check_only = action == "check"
                            || args
                                .get("check_only")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                        let held_by = opt_str(&args, "held_by");
                        let override_hold = args
                            .get("override_hold")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let ack_expired = args
                            .get("ack_expired")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let r = engine.claim_with_hold_override(
                            agent_override,
                            harness_override,
                            globs,
                            mode,
                            capacity,
                            intent,
                            ttl,
                            force,
                            reason,
                            strict,
                            check_only,
                            held_by,
                            override_hold,
                            ack_expired,
                            allow_secret_like,
                        )?;
                        if !r.conflicts.is_empty() {
                            op_signals.insert("conflicts_detected".into(), r.conflicts.len());
                        }
                        if !r.protected_warnings.is_empty() {
                            op_signals
                                .insert("protected_warnings".into(), r.protected_warnings.len());
                        }
                        if !r.lane_warnings.is_empty() {
                            op_signals.insert("lane_warnings".into(), r.lane_warnings.len());
                        }
                        if !r.expired_external_advisories.is_empty() {
                            op_signals.insert(
                                "expired_external_advisories".into(),
                                r.expired_external_advisories.len(),
                            );
                        }
                        serde_json::to_value(&r).map_err(|e| AppError::Internal(anyhow::anyhow!(e)))
                    }
                    "release" => {
                        let globs = str_array(&args, "globs");
                        // `release` + `claim_id` releases that one claim. It does not go
                        // through the glob match, which would also end the caller's other
                        // claims that overlap it.
                        let report = match opt_str(&args, "claim_id") {
                            Some(claim_id) if globs.is_empty() => crate::store::ReleaseReport {
                                released_ids: engine.release_claim(
                                    agent_override,
                                    harness_override,
                                    &claim_id,
                                )?,
                                ..Default::default()
                            },
                            None if globs.is_empty() => {
                                return Err(AppError::InvalidInput(
                                    "`release` needs `globs` or `claim_id`; `release_all` releases everything"
                                        .into(),
                                ))
                            }
                            _ => engine.release(
                                agent_override,
                                harness_override,
                                Some(globs),
                                false,
                            )?,
                        };
                        serde_json::to_value(&report)
                            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))
                    }
                    "release_all" => {
                        let report =
                            engine.release(agent_override, harness_override, None, true)?;
                        serde_json::to_value(&report)
                            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))
                    }
                    "request_release" => {
                        let claim_id = req_str(&args, "claim_id")?;
                        let globs = str_array(&args, "globs");
                        let reason = req_str(&args, "reason")?;
                        let timeout_secs = args.get("timeout_seconds").and_then(|v| v.as_i64());
                        let req = engine.request_claim_release(
                            agent_override,
                            harness_override,
                            &claim_id,
                            globs,
                            &reason,
                            timeout_secs,
                        )?;
                        Ok(json!({ "release_request": req }))
                    }
                    "release_part" => {
                        let claim_id = req_str(&args, "claim_id")?;
                        let globs = str_array(&args, "globs");
                        let claim = engine.release_claim_part(
                            agent_override,
                            harness_override,
                            &claim_id,
                            globs,
                        )?;
                        Ok(json!({ "claim": claim }))
                    }
                    "accept_release" => {
                        let request_id = req_str(&args, "request_id")?;
                        let (req, claim) = engine.accept_claim_release(
                            agent_override,
                            harness_override,
                            &request_id,
                        )?;
                        Ok(json!({ "release_request": req, "claim": claim }))
                    }
                    "decline_release" => {
                        let request_id = req_str(&args, "request_id")?;
                        let reason = opt_str(&args, "reason");
                        let req = engine.decline_claim_release(
                            agent_override,
                            harness_override,
                            &request_id,
                            reason.as_deref(),
                        )?;
                        Ok(json!({ "release_request": req }))
                    }
                    other => Err(AppError::InvalidInput(format!(
                        "invalid parley_claim action `{other}`; expected acquire|release|release_all|request_release|release_part|accept_release|decline_release"
                    ))),
                }
            }
            "parley_task" => {
                let action = opt_str(&args, "action").unwrap_or_else(|| "upsert".to_string());
                match action.as_str() {
                    // `add`/`update` are what agents reach for first; both mean upsert.
                    "upsert" | "add" | "update" => {
                        let depends_on = opt_str_array(&args, "depends_on");
                        let scope = opt_str_array(&args, "scope");
                        let doc_refs = opt_str_array(&args, "doc_refs");
                        let reviewers = opt_str_array(&args, "reviewers");
                        let task = engine.upsert_task_req(
                            agent_override,
                            harness_override,
                            crate::store::TaskUpsertRequest {
                                id: opt_str(&args, "id"),
                                kind: opt_str(&args, "kind"),
                                title: opt_str(&args, "title"),
                                status: opt_str(&args, "status"),
                                owner: opt_str(&args, "owner"),
                                scope,
                                repro_cmd: opt_str(&args, "repro_cmd"),
                                depends_on,
                                acceptance: opt_str(&args, "acceptance"),
                                doc_refs,
                                durable: args.get("durable").and_then(|v| v.as_bool()),
                                url: opt_str(&args, "url"),
                                head: opt_str(&args, "head"),
                                base: opt_str(&args, "base"),
                                ci: opt_str(&args, "ci"),
                                review: opt_str(&args, "review"),
                                reviewers,
                                writer: opt_str(&args, "writer"),
                                observed_at: opt_str(&args, "observed_at"),
                                owner_only: args.get("owner_only").and_then(|v| v.as_bool()),
                                allow_secret_like,
                                note: opt_str(&args, "note"),
                                ..Default::default()
                            },
                        )?;
                        let warnings = task.warnings.clone();
                        let mut out = json!({ "task": task });
                        if !warnings.is_empty() {
                            out["warnings"] = json!(warnings);
                        }
                        Ok(out)
                    }
                    "list" => {
                        let include_done = args
                            .get("include_done")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let owner = args
                            .get("owner")
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        let status = args
                            .get("status")
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        let updated_since = args
                            .get("updated_since")
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        let compact = args
                            .get("compact")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let limit = args
                            .get("limit")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as usize)
                            .unwrap_or(25);
                        engine.read_committed_records();
                        let res =
                            engine
                                .store
                                .list_tasks_filtered(&crate::store::TaskListFilter {
                                    include_done,
                                    owner,
                                    status,
                                    updated_since,
                                    limit: (limit > 0).then_some(limit),
                                })?;
                        let tasks_json = if compact {
                            json!(res
                                .tasks
                                .iter()
                                .map(|t| json!({
                                    "id": t.id,
                                    "kind": t.kind,
                                    "status": t.status,
                                    "owner": t.owner,
                                    "title": t.title,
                                    "updated_at": t.updated_at,
                                }))
                                .collect::<Vec<_>>())
                        } else {
                            json!(res.tasks)
                        };
                        Ok(json!({
                            "tasks": tasks_json,
                            "total": res.total_matched,
                            "remaining": res.remaining,
                        }))
                    }
                    "batch" => {
                        let mut items = args
                            .get("items")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .ok_or_else(|| {
                                AppError::InvalidInput("`items` array is required for batch".into())
                            })?;
                        allow_in_items(&mut items, allow_secret_like);
                        let report =
                            engine.batch_upsert_tasks(agent_override, harness_override, items)?;
                        Ok(json!(report))
                    }
                    "sync_github" => {
                        let dry_run = args
                            .get("dry_run")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let id = opt_str(&args, "id");
                        let report = engine.sync_tasks_github(
                            agent_override,
                            harness_override,
                            id.as_deref(),
                            dry_run,
                        )?;
                        Ok(json!(report))
                    }
                    "note" => {
                        let id = opt_str(&args, "id")
                            .ok_or_else(|| AppError::InvalidInput("`id` is required for note".into()))?;
                        let body = opt_str(&args, "note")
                            .or_else(|| opt_str(&args, "body"))
                            .ok_or_else(|| AppError::InvalidInput("`note` (or `body`) is required".into()))?;
                        let note = engine.add_task_note(
                            agent_override,
                            harness_override,
                            &id,
                            &body,
                            allow_secret_like,
                        )?;
                        Ok(json!({ "note": note }))
                    }
                    other => Err(AppError::InvalidInput(format!(
                        "invalid parley_task action `{other}`; expected upsert (aliases: add, update)|list|batch|sync_github|note"
                    ))),
                }
            }
            "parley_fact" => {
                if opt_str(&args, "action").as_deref() == Some("batch")
                    || (args.get("items").is_some() && args.get("key").is_none())
                {
                    let mut items = args
                        .get("items")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .ok_or_else(|| {
                            AppError::InvalidInput("`items` array is required for batch".into())
                        })?;
                    allow_in_items(&mut items, allow_secret_like);
                    let report =
                        engine.batch_record_facts(agent_override, harness_override, items)?;
                    return Ok(json!(report));
                }
                let key = opt_str(&args, "key")
                    .ok_or_else(|| AppError::InvalidInput("`key` is required".into()))?;
                let statement = opt_str(&args, "statement")
                    .ok_or_else(|| AppError::InvalidInput("`statement` is required".into()))?;
                let scope = str_array(&args, "scope");
                let doc_refs = str_array(&args, "doc_refs");
                let evidence = args
                    .get("evidence")
                    .filter(|v| !v.is_null())
                    .map(|v| serde_json::from_value::<FactEvidence>(v.clone()))
                    .transpose()
                    .map_err(|e| AppError::InvalidInput(format!("invalid evidence: {e}")))?;
                let pinned = args
                    .get("pinned")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let durable = args
                    .get("durable")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let fact = engine.record_fact(
                    agent_override,
                    harness_override,
                    key,
                    statement,
                    scope,
                    evidence,
                    doc_refs,
                    pinned,
                    durable,
                    allow_secret_like,
                )?;
                Ok(json!({
                    "fact": fact,
                    "superseded_id": fact.supersedes_id
                }))
            }
            "parley_message" => {
                let ack_seqs: Vec<i64> = args
                    .get("ack_seqs")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect())
                    .unwrap_or_default();
                let body_opt = opt_str(&args, "body");
                if !ack_seqs.is_empty() && body_opt.is_none() {
                    let (_, acked) =
                        engine.ack_messages(agent_override, harness_override, ack_seqs)?;
                    return Ok(json!({ "acked": acked }));
                }
                let to = match args.get("to") {
                    Some(Value::String(s)) => vec![s.clone()],
                    _ => str_array(&args, "to"),
                };
                let kind = opt_str(&args, "kind").unwrap_or_else(|| "info".to_string());
                let corrects = str_or_int_array(&args, "corrects");
                let retracts = str_or_int_array(&args, "retracts");
                let body = match body_opt {
                    Some(b) => b,
                    None if !retracts.is_empty() && corrects.is_empty() => String::new(),
                    None => {
                        return Err(AppError::InvalidInput("`body` is required".into()));
                    }
                };
                let refs = str_array(&args, "refs");
                let thread_id = opt_str(&args, "thread_id");
                let reply_to_arg = opt_str(&args, "reply_to");
                let answers_arg = opt_str(&args, "answers");
                if reply_to_arg.is_some()
                    && answers_arg.is_some()
                    && reply_to_arg.as_deref() != answers_arg.as_deref()
                {
                    return Err(AppError::InvalidInput(
                        "cannot pass differing `reply_to` and `answers`".into(),
                    ));
                }
                let mut refs = refs;
                let mut reply_to = reply_to_arg.or(answers_arg);
                // Agents answer a request task with `answers: "<task id>"`; that is a
                // reference to the task, not a reply to a message.
                if let Some(target) = reply_to.clone() {
                    let looks_like_seq = target.trim_start_matches('#').parse::<i64>().is_ok();
                    if !looks_like_seq && engine.store.get_task(&target)?.is_some() {
                        if !refs.contains(&target) {
                            refs.push(target);
                        }
                        reply_to = None;
                    }
                }
                let allow_unknown_recipient = args
                    .get("allow_unknown_recipient")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let msg = engine.send_message_with_corrections(
                    agent_override,
                    harness_override,
                    to,
                    kind,
                    body,
                    refs,
                    thread_id,
                    reply_to,
                    corrects,
                    retracts,
                    allow_secret_like,
                    allow_unknown_recipient,
                )?;
                let acked = if !ack_seqs.is_empty() {
                    Some(
                        engine
                            .ack_messages(agent_override, harness_override, ack_seqs)?
                            .1,
                    )
                } else {
                    None
                };
                let mut payload = json!({
                    "seq": msg.seq,
                    "id": msg.id,
                    "to": msg.to,
                    "thread_id": msg.thread_id,
                    "created_at": msg.created_at
                });
                if !msg.corrects.is_empty() {
                    payload["corrects"] = json!(msg.corrects);
                }
                if !msg.retracts.is_empty() {
                    payload["retracts"] = json!(msg.retracts);
                }
                if let Some(a) = acked {
                    payload["acked"] = json!(a);
                }
                if !msg.warnings.is_empty() {
                    payload["warnings"] = json!(msg.warnings);
                }
                Ok(payload)
            }
            "parley_propose" => {
                let action = opt_str(&args, "action").unwrap_or_else(|| "create".to_string());
                match action.as_str() {
                    "create" => {
                        let title = opt_str(&args, "title")
                            .ok_or_else(|| AppError::InvalidInput("`title` is required".into()))?;
                        let body = opt_str(&args, "body")
                            .ok_or_else(|| AppError::InvalidInput("`body` is required".into()))?;
                        let max_rounds = args
                            .get("max_rounds")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32);
                        let durable = args
                            .get("durable")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let p = engine.create_proposal(
                            agent_override,
                            harness_override,
                            opt_str(&args, "key"),
                            title,
                            body,
                            str_array(&args, "scope"),
                            str_array(&args, "doc_refs"),
                            max_rounds,
                            durable,
                            allow_secret_like,
                        )?;
                        Ok(json!({ "proposal": p }))
                    }
                    "vote" => {
                        let proposal_id = opt_str(&args, "proposal_id").ok_or_else(|| {
                            AppError::InvalidInput("`proposal_id` is required".into())
                        })?;
                        let stance = opt_str(&args, "stance")
                            .ok_or_else(|| AppError::InvalidInput("`stance` is required".into()))?;
                        let escalate = args
                            .get("escalate")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let ratify = args
                            .get("ratify")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let outcome = engine.vote_proposal(
                            agent_override,
                            harness_override,
                            proposal_id,
                            stance,
                            opt_str(&args, "note"),
                            escalate,
                            ratify,
                            allow_secret_like,
                        )?;
                        if outcome.ratified_fact.is_some() {
                            op_signals.insert("proposals_ratified".into(), 1);
                        }
                        Ok(serde_json::to_value(&outcome)
                            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?)
                    }
                    "list" => {
                        let include_closed = args
                            .get("include_closed")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        engine.read_committed_records();
                        let proposals = engine.store.list_proposals(!include_closed)?;
                        Ok(json!({ "proposals": proposals }))
                    }
                    other => Err(AppError::InvalidInput(format!(
                        "invalid parley_propose action `{other}`; expected create|vote|list"
                    ))),
                }
            }
            "parley_wait" => {
                let thread_id = opt_str(&args, "thread_id");
                let since_seq = args.get("since_seq").and_then(|v| v.as_i64());
                let watch_globs = str_array(&args, "watch_globs");
                let on_handoff = args
                    .get("on_handoff")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                // MCP clients cut a tool call off at about 60 seconds and the agent then
                // gets an error instead of the wait result. Answer inside that window and
                // let the agent call again; the cursor makes consecutive waits seamless.
                let requested = args
                    .get("timeout_seconds")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(30);
                let timeout = requested.min(mcp_wait_cap_secs());
                let res = engine.wait(
                    agent_override,
                    harness_override,
                    thread_id.as_deref(),
                    since_seq,
                    timeout,
                    &watch_globs,
                    on_handoff,
                )?;
                if !res.woke_up {
                    op_signals.insert("wait_timeout".into(), 1);
                }
                let mut val = serde_json::to_value(&res)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
                if !res.woke_up && requested > timeout {
                    val["wait_again_seconds"] = json!(requested - timeout);
                }
                Ok(val)
            }
            "parley_handoff" => {
                let action = opt_str(&args, "action").unwrap_or_else(|| "create".to_string());
                match action.as_str() {
                    "create" => {
                        let summary = opt_str(&args, "summary").ok_or_else(|| {
                            AppError::InvalidInput("`summary` is required".into())
                        })?;
                        let verified = verified_commands(&args)?.unwrap_or_default();
                        let allow_unknown_recipient = args
                            .get("allow_unknown_recipient")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let h = engine.create_handoff(
                            agent_override,
                            harness_override,
                            opt_str(&args, "to"),
                            opt_str(&args, "task_id"),
                            summary,
                            str_array(&args, "changed_files"),
                            verified,
                            str_array(&args, "remaining"),
                            str_array(&args, "risks"),
                            args.get("durable")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            opt_str(&args, "supersedes"),
                            allow_secret_like,
                            allow_unknown_recipient,
                        )?;
                        let warnings = h.warnings.clone();
                        let mut out = json!({ "handoff": h });
                        if !warnings.is_empty() {
                            out["warnings"] = json!(warnings);
                        }
                        Ok(out)
                    }
                    "accept" => {
                        let handoff_id = opt_str(&args, "handoff_id").ok_or_else(|| {
                            AppError::InvalidInput("`handoff_id` is required".into())
                        })?;
                        let force = args
                            .get("force")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let h = engine.accept_handoff(
                            agent_override,
                            harness_override,
                            &handoff_id,
                            force,
                            opt_str(&args, "reason").as_deref(),
                        )?;
                        if caller_identity
                            .as_ref()
                            .is_some_and(|(aid, _)| h.from != *aid)
                        {
                            op_signals.insert("handoffs_accepted".into(), 1);
                        }
                        Ok(json!({ "handoff": h }))
                    }
                    "dismiss" => {
                        let handoff_id = opt_str(&args, "handoff_id").ok_or_else(|| {
                            AppError::InvalidInput("`handoff_id` is required".into())
                        })?;
                        let h = engine.dismiss_handoff(
                            agent_override,
                            harness_override,
                            &handoff_id,
                        )?;
                        Ok(json!({ "handoff": h }))
                    }
                    "amend" => {
                        let handoff_id = opt_str(&args, "handoff_id").ok_or_else(|| {
                            AppError::InvalidInput("`handoff_id` is required".into())
                        })?;
                        let to = if args.get("to").is_some() {
                            Some(opt_str(&args, "to"))
                        } else {
                            None
                        };
                        let task_id = if args.get("task_id").is_some() {
                            Some(opt_str(&args, "task_id"))
                        } else {
                            None
                        };
                        let changed_files = args
                            .get("changed_files")
                            .map(|_| str_array(&args, "changed_files"));
                        let verified = verified_commands(&args)?;
                        let remaining = args
                            .get("remaining")
                            .map(|_| str_array(&args, "remaining"));
                        let risks = args.get("risks").map(|_| str_array(&args, "risks"));
                        let durable = args.get("durable").and_then(|v| v.as_bool());
                        let allow_unknown_recipient = args
                            .get("allow_unknown_recipient")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let h = engine.amend_handoff(
                            agent_override,
                            harness_override,
                            &handoff_id,
                            to,
                            task_id,
                            opt_str(&args, "summary"),
                            changed_files,
                            verified,
                            remaining,
                            risks,
                            durable,
                            allow_secret_like,
                            allow_unknown_recipient,
                        )?;
                        let warnings = h.warnings.clone();
                        let mut out = json!({ "handoff": h });
                        if !warnings.is_empty() {
                            out["warnings"] = json!(warnings);
                        }
                        Ok(out)
                    }
                    other => Err(AppError::InvalidInput(format!(
                        "invalid parley_handoff action `{other}`; expected create|accept|dismiss|amend"
                    ))),
                }
            }
            "parley_board" => {
                let mine = args.get("mine").and_then(|v| v.as_bool()).unwrap_or(false);
                let owner = if mine {
                    Some(
                        caller_identity
                            .as_ref()
                            .map(|(a, _)| a.clone())
                            .unwrap_or_else(|| "unknown".to_string()),
                    )
                } else {
                    opt_str(&args, "owner")
                };
                let all = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
                let since_seq = args.get("since_seq").and_then(|v| v.as_i64());
                let include_unattended_changes = args
                    .get("include_unattended_changes")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                let report = engine.board_with_query(
                    owner.as_deref(),
                    all,
                    since_seq,
                    include_unattended_changes,
                    limit,
                )?;
                if !want_json {
                    text_override = Some(crate::format_board_markdown(&report));
                }
                Ok(json!(report))
            }
            "parley_act" => {
                let action = opt_str(&args, "action").unwrap_or_else(|| "record".to_string());
                match action.as_str() {
                    "list" => {
                        let target = opt_str(&args, "target");
                        let limit =
                            args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                        let actions = engine.list_actions(target.as_deref(), limit)?;
                        Ok(json!({ "actions": actions }))
                    }
                    "record" => {
                        let kind = opt_str(&args, "kind")
                            .ok_or_else(|| AppError::InvalidInput("`kind` is required".into()))?;
                        let target = opt_str(&args, "target")
                            .ok_or_else(|| AppError::InvalidInput("`target` is required".into()))?;
                        let sha = opt_str(&args, "sha");
                        let claim_id =
                            opt_str(&args, "claim_id").or_else(|| opt_str(&args, "claim"));
                        let note = opt_str(&args, "note");
                        let by_request = opt_str(&args, "by_request");
                        let planned = args
                            .get("planned")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let override_hold = args
                            .get("override_hold")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let res = engine.record_action(
                            agent_override,
                            harness_override,
                            crate::RecordActionInput {
                                kind: &kind,
                                target: &target,
                                sha: sha.as_deref(),
                                claim_id: claim_id.as_deref(),
                                note: note.as_deref(),
                                by_request: by_request.as_deref(),
                                planned,
                                allow_secret_like,
                                override_hold,
                            },
                        )?;
                        Ok(json!(res))
                    }
                    other => Err(AppError::InvalidInput(format!(
                        "invalid parley_act action `{other}`; expected record|list"
                    ))),
                }
            }
            "parley_hold" => {
                let action = opt_str(&args, "action").unwrap_or_else(|| "set".to_string());
                match action.as_str() {
                    "set" => {
                        let target = opt_str(&args, "target")
                            .ok_or_else(|| AppError::InvalidInput("`target` is required".into()))?;
                        let reason = opt_str(&args, "reason")
                            .ok_or_else(|| AppError::InvalidInput("`reason` is required".into()))?;
                        let until = opt_str(&args, "until");
                        let hold = engine.set_hold(
                            agent_override,
                            harness_override,
                            &target,
                            &reason,
                            until.as_deref(),
                            allow_secret_like,
                        )?;
                        Ok(json!({ "hold": hold }))
                    }
                    "release" => {
                        let target = opt_str(&args, "target")
                            .or_else(|| opt_str(&args, "hold_id"))
                            .ok_or_else(|| {
                                AppError::InvalidInput("`target` (or `hold_id`) is required".into())
                            })?;
                        let released =
                            engine.release_hold(agent_override, harness_override, &target)?;
                        Ok(json!({ "released": released, "target": target }))
                    }
                    "list" => {
                        let include_inactive =
                            args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
                        let target = opt_str(&args, "target");
                        let holds = engine.list_holds(include_inactive, target.as_deref())?;
                        Ok(json!({ "holds": holds }))
                    }
                    other => Err(AppError::InvalidInput(format!(
                        "invalid parley_hold action `{other}`; expected set|release|list"
                    ))),
                }
            }
            "parley_leave" => {
                let summary = opt_str(&args, "summary");
                let keep_claims = args
                    .get("keep_claims")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let is_final = args.get("final").and_then(|v| v.as_bool()).unwrap_or(false)
                    || args.get("returning").and_then(|v| v.as_bool()) == Some(false);
                let reason = opt_str(&args, "reason");
                let task_id = opt_str(&args, "task_id");
                let task_status = opt_str(&args, "task_status");
                let task_note = opt_str(&args, "task_note");
                // Read before leaving: what the agent walks away from without having read.
                let unread_at_leave = engine
                    .inbox_hint(agent_override, harness_override)
                    .ok()
                    .flatten();
                let (agent_id, released) = engine.leave_detailed(
                    agent_override,
                    harness_override,
                    summary.as_deref(),
                    keep_claims,
                    is_final,
                    reason.as_deref(),
                    task_id.as_deref(),
                    task_status.as_deref(),
                    task_note.as_deref(),
                    allow_secret_like,
                )?;
                let stop_reason = if is_final {
                    reason.or_else(|| summary.clone())
                } else {
                    None
                };
                let status_label = if is_final { "stopped" } else { "left" };
                let mut left = json!({
                    "agent_id": agent_id,
                    "released_claims": released,
                    "keep_claims": keep_claims,
                    "final": is_final,
                    "returning": !is_final,
                    "stop_reason": stop_reason,
                    "task_id": task_id,
                    "task_status": task_status,
                    "status": status_label,
                });
                if let Some(hint) = unread_at_leave {
                    left["unread_at_leave"] = json!(hint);
                }
                Ok(left)
            }
            other => Err(AppError::InvalidInput(format!("unknown tool `{other}`"))),
        }?;

        if let Some(obj) = val.as_object_mut() {
            if matches!(
                name,
                "parley_claim"
                    | "parley_task"
                    | "parley_fact"
                    | "parley_message"
                    | "parley_propose"
                    | "parley_handoff"
            ) {
                if let Ok(Some(hint)) = engine.inbox_hint(agent_override, harness_override) {
                    obj.insert("inbox_hint".to_string(), json!(hint));
                }
            }
            if engine.store.is_sweep_outdated().unwrap_or(false) {
                let store_sweep = engine
                    .store
                    .stored_sweep_rules_version()
                    .unwrap_or(crate::SWEEP_RULES_VERSION);
                obj.insert(
                    "upgrade_warning".to_string(),
                    json!(format!(
                        "This Parley MCP server is running outdated sweep rules v{} (store requires v{}). Restart your Parley MCP server/client to apply current lease sweep rules.",
                        crate::SWEEP_RULES_VERSION, store_sweep
                    )),
                );
            } else if let Ok(Some(notice)) = engine.store.upgrade_notice_for_current_build() {
                obj.insert("upgrade_warning".to_string(), json!(notice));
            }
        }
        opened_engine = Some(engine);
        Ok(val)
    })();

    if res.is_ok() && name != "parley_discover" {
        if !state.init_root_bound && state.bound_workspace.is_none() && workspace_override.is_some()
        {
            if let Some(ref eng) = opened_engine {
                state.bound_workspace = Some(PathBuf::from(eng.worktree_str()));
            }
        }
        if let Some(ref eng) = opened_engine {
            state.last_store_dir = Some(eng.store_dir.clone());
            let explicit_agent = args
                .get("agent_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            let tracked_agent = if name == "parley_join"
                || explicit_agent
                || (state.window.is_some() && state.bound_agent.is_none())
            {
                caller_identity.as_ref().map(|(a, _)| a.as_str())
            } else {
                state.bound_agent.as_deref()
            };
            let _ = eng
                .store
                .touch_mcp_server(std::process::id(), &state.transport, tracked_agent);
        }
        if let Some((ref aid, ref hid)) = caller_identity {
            // A window's agent is looked up on every call: the window's first hook may
            // correct it, and it differs between checkouts.
            let explicit = opt_str(&args, "agent_id").is_some();
            if state.bound_agent.is_none() && (explicit || state.window.is_none()) {
                state.bound_agent = Some(aid.clone());
            }
            if state.bound_harness.is_none()
                || (state.bound_harness.as_deref() == Some("other") && hid != "other")
            {
                state.bound_harness = Some(hid.clone());
            }
        }
    }

    notes.extend(crate::security::take_warnings());
    let out = match res {
        Ok(mut val) => {
            if let (false, Some(obj)) = (notes.is_empty(), val.as_object_mut()) {
                obj.insert(NOTES.to_string(), json!(notes));
            }
            let text = if want_json {
                serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_string())
            } else if let Some(rendered) = text_override.take() {
                crate::mcp_text::with_notices(rendered, &val)
            } else {
                let action = args.get("action").and_then(|v| v.as_str());
                crate::mcp_text::render_ok(name, action, &val)
            };
            let resp_tokens = crate::util::estimate_tokens(&text);
            if let Some(ref engine) = opened_engine {
                let rec = if let Some((mode, norm_h, meta)) = brief_meta {
                    let aid = caller_identity
                        .as_ref()
                        .map(|(a, _)| a.as_str())
                        .or(agent_override)
                        .unwrap_or("anonymous");
                    crate::telemetry::TelemetryRecord::from_brief(
                        "mcp",
                        "mcp.parley_brief",
                        aid,
                        &norm_h,
                        &mode,
                        req_tokens,
                        resp_tokens,
                        &meta,
                    )
                } else {
                    let aid = caller_identity
                        .as_ref()
                        .map(|(a, _)| a.as_str())
                        .or(agent_override);
                    let hid = caller_identity
                        .as_ref()
                        .map(|(_, h)| h.as_str())
                        .or(harness_override);
                    let outcome = if op_signals.contains_key("wait_timeout") {
                        "timeout"
                    } else {
                        "ok"
                    };
                    let mut rec = crate::telemetry::TelemetryRecord::simple(
                        "mcp",
                        &format!("mcp.{name}"),
                        aid,
                        hid,
                        req_tokens,
                        resp_tokens,
                        outcome,
                    );
                    rec.signals = op_signals;
                    rec
                };
                engine.record_telemetry(rec);
            }
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            })
        }
        Err(err) => {
            let mut err_payload = match &err {
                AppError::StrictConflict { message, conflicts } => json!({
                    "error": message,
                    "exit_code": err.exit_code(),
                    "conflicts": conflicts
                }),
                _ => json!({
                    "error": err.to_string(),
                    "exit_code": err.exit_code()
                }),
            };
            if !notes.is_empty() {
                err_payload[NOTES] = json!(notes);
            }
            let text = if want_json {
                serde_json::to_string(&err_payload).unwrap_or_else(|_| err.to_string())
            } else {
                crate::mcp_text::render_err(&err_payload)
            };
            let resp_tokens = crate::util::estimate_tokens(&text);
            if name != "parley_discover" {
                if let Ok(target_cwd) = resolve_target_cwd(&base_cwd, workspace_override.as_deref())
                {
                    if let Ok(engine) =
                        open_engine(&target_cwd, store_override, state.window.as_ref())
                    {
                        let ident = engine.identity(agent_override, harness_override).ok();
                        let aid = ident.as_ref().map(|(a, _)| a.as_str()).or(agent_override);
                        let hid = ident.as_ref().map(|(_, h)| h.as_str()).or(harness_override);
                        let (outcome, conflict_cnt) = match &err {
                            AppError::StrictConflict { conflicts, .. } => {
                                ("blocked", conflicts.len().max(1))
                            }
                            _ => ("error", 0),
                        };
                        engine.record_telemetry(
                            crate::telemetry::TelemetryRecord::simple(
                                "mcp",
                                &format!("mcp.{name}"),
                                aid,
                                hid,
                                req_tokens,
                                resp_tokens,
                                outcome,
                            )
                            .with_signal("conflicts_detected", conflict_cnt),
                        );
                    }
                }
            }
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": true
            })
        }
    };
    out
}

fn parse_resource_uri(uri: &str) -> (&str, Option<String>) {
    let Some((base, query)) = uri.split_once('?') else {
        return (uri, None);
    };
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "workspace" && !v.is_empty() {
                let plus_fixed = v.replace('+', " ");
                return (base, Some(decode_percent(&plus_fixed)));
            }
        }
    }
    (base, None)
}

fn read_resource(
    session_cwd: &Path,
    store_override: Option<&Path>,
    default_agent: Option<&str>,
    default_harness: Option<&str>,
    window: Option<&Window>,
    uri: &str,
) -> Result<Value, (i32, String)> {
    let (base_uri, ws) = parse_resource_uri(uri);
    let target_cwd =
        resolve_target_cwd(session_cwd, ws.as_deref()).map_err(|e| (-32602, e.to_string()))?;
    let engine =
        open_engine(&target_cwd, store_override, window).map_err(|e| (-32000, e.to_string()))?;

    match base_uri {
        "parley://brief" => {
            let brief = engine
                .brief(
                    default_agent,
                    default_harness,
                    None,
                    None,
                    None,
                    None,
                    Vec::new(),
                    "full".to_string(),
                    None,
                    None,
                    false,
                )
                .map_err(|e| (-32000, e.to_string()))?;
            let md = format_brief_markdown(&brief);
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": md
                }]
            }))
        }
        "parley://peers" => {
            let sessions = engine
                .store
                .list_sessions(false)
                .map_err(|e| (-32000, e.to_string()))?;
            let claims = engine
                .store
                .list_claims(false)
                .map_err(|e| (-32000, e.to_string()))?;
            let text = serde_json::to_string(&json!({
                "project_id": engine.project_id,
                "sessions": sessions,
                "claims": claims
            }))
            .unwrap_or_default();
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": text
                }]
            }))
        }
        "parley://messages/unread" => {
            let agent_id = engine
                .resolve_agent(default_agent, default_harness)
                .map_err(|e| (-32000, e.to_string()))?;
            let cursor = engine
                .store
                .get_cursor(&agent_id)
                .map_err(|e| (-32000, e.to_string()))?;
            let msgs = engine
                .store
                .list_messages_since(cursor)
                .map_err(|e| (-32000, e.to_string()))?;
            let text = serde_json::to_string(&msgs).unwrap_or_default();
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": text
                }]
            }))
        }
        "parley://proposals/open" => {
            let props = engine
                .store
                .list_proposals(true)
                .map_err(|e| (-32000, e.to_string()))?;
            let text = serde_json::to_string(&props).unwrap_or_default();
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": text
                }]
            }))
        }
        _ => Err((-32002, format!("unknown resource URI: {uri}"))),
    }
}

fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn req_str(v: &Value, key: &str) -> Result<String, AppError> {
    opt_str(v, key).ok_or_else(|| AppError::InvalidInput(format!("missing required `{key}`")))
}

/// Longest a single `parley_wait` call blocks over MCP (see the handler).
const MCP_WAIT_CAP_SECS: u64 = 50;

/// The cap in force: `PARLEY_MCP_WAIT_CAP_SECS` overrides it for clients whose tool-call
/// timeout is not the usual 60 seconds.
fn mcp_wait_cap_secs() -> u64 {
    std::env::var("PARLEY_MCP_WAIT_CAP_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(MCP_WAIT_CAP_SECS)
}

fn str_array(v: &Value, key: &str) -> Vec<String> {
    v.get(key).map(lenient_str_list).unwrap_or_default()
}

/// Reads a list of strings the way agents actually send one: a JSON array, a single
/// string, or an array that was serialized into a string (`"[\"a\",\"b\"]"`).
fn lenient_str_list(v: &Value) -> Vec<String> {
    match v {
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        Value::String(s) => {
            let t = s.trim();
            if t.starts_with('[') {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(t) {
                    return arr
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect();
                }
            }
            if t.is_empty() {
                Vec::new()
            } else {
                vec![t.to_string()]
            }
        }
        _ => Vec::new(),
    }
}

/// Moves the first alias that is present into `canonical` when `canonical` is absent.
fn adopt_alias(args: &mut Value, canonical: &str, aliases: &[&str]) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if obj.get(canonical).is_some_and(|v| !v.is_null()) {
        return;
    }
    for alias in aliases {
        if let Some(v) = obj.remove(*alias) {
            if !v.is_null() {
                obj.insert(canonical.to_string(), v);
                return;
            }
        }
    }
}

/// Harnesses that load tool schemas on demand let the model make its first call from the
/// tool name alone, so it guesses parameter names. Rewrite the guesses seen in real
/// sessions to the canonical parameters instead of failing the call and paying for a retry.
fn normalize_args(name: &str, args: &mut Value) {
    match name {
        "parley_claim" => {
            adopt_alias(
                args,
                "globs",
                &["paths", "path", "files", "file", "glob", "patterns"],
            );
        }
        "parley_message" => {
            adopt_alias(args, "body", &["message", "text", "content"]);
            if let Some(kind) = opt_str(args, "kind") {
                let canonical = match kind.to_ascii_lowercase().as_str() {
                    "answer" | "reply" | "response" | "note" | "status" | "update" | "fyi" => {
                        Some("info")
                    }
                    "ask" => Some("question"),
                    "warn" => Some("warning"),
                    "block" | "blocked" => Some("blocker"),
                    _ => None,
                };
                if let Some(k) = canonical {
                    args["kind"] = Value::String(k.to_string());
                }
            }
        }
        "parley_fact" => {
            adopt_alias(args, "statement", &["value", "text", "fact"]);
            // `evidence: "docs/DEV.md"` is a pointer to what was inspected; a bare hash is a commit.
            if let Some(Value::String(src)) = args.get("evidence").cloned() {
                let src = src.trim().to_string();
                let is_sha =
                    (7..=40).contains(&src.len()) && src.chars().all(|c| c.is_ascii_hexdigit());
                if is_sha {
                    args["evidence"] = json!({ "kind": "commit", "commit": src });
                } else {
                    args["evidence"] = json!({ "kind": "inspection" });
                    if !src.is_empty() {
                        let mut refs = args
                            .get("doc_refs")
                            .map(lenient_str_list)
                            .unwrap_or_default();
                        if !refs.contains(&src) {
                            refs.push(src);
                        }
                        args["doc_refs"] = json!(refs);
                    }
                }
            }
        }
        "parley_task" => {
            adopt_alias(args, "id", &["task_id"]);
            adopt_alias(args, "title", &["name", "summary"]);
        }
        "parley_handoff" => {
            adopt_alias(args, "handoff_id", &["id"]);
            adopt_alias(args, "summary", &["body", "message"]);
        }
        "parley_propose" => {
            adopt_alias(args, "proposal_id", &["id"]);
            adopt_alias(args, "stance", &["vote"]);
        }
        _ => {}
    }
}

/// The override of a batch counts for every item that doesn't say otherwise.
fn allow_in_items(items: &mut [Value], allow_secret_like: bool) {
    if allow_secret_like {
        for item in items.iter_mut().filter_map(Value::as_object_mut) {
            item.entry("allow_secret_like").or_insert(json!(true));
        }
    }
}

/// Names the parameters of a call that its tool doesn't have. They would do nothing, and the
/// caller would think they did.
fn unknown_parameters(tool: &str, args: &Value) -> Vec<String> {
    let definitions = tool_definitions();
    let known = definitions
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["name"] == tool)
        .map(|t| &t["inputSchema"]["properties"]);
    let (Some(known), Some(sent)) = (known.and_then(Value::as_object), args.as_object()) else {
        return Vec::new();
    };
    let unknown: Vec<String> = sent
        .iter()
        .filter(|(key, value)| {
            !value.is_null()
                && !known.contains_key(*key)
                && *key != "format"
                && !(tool == "parley_act" && *key == "claim")
        })
        .map(|(key, _)| key.clone())
        .collect();
    if unknown.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "{tool} didn't use these parameters, because it doesn't have them or got them under another name too: {}",
        crate::config::shown_names(&unknown)
    )]
}

/// Test results of a handoff: a list of commands, one command, or the list serialized into a
/// string. `None` when nothing was sent. The receiver relies on these, so anything that would
/// be lost or guessed is refused instead.
fn verified_commands(args: &Value) -> Result<Option<Vec<VerifiedCommand>>, AppError> {
    let sent = match args.get("verified") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(None),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v @ (Value::Array(_) | Value::Object(_))) => v,
            _ => Value::String(s.clone()),
        },
        Some(v) => v.clone(),
    };
    let items = match sent {
        Value::Array(items) => items,
        one => vec![one],
    };
    items
        .iter()
        .map(verified_command)
        .collect::<Result<Vec<_>, String>>()
        .map(Some)
        .map_err(|why| {
            AppError::InvalidInput(format!(
                "cannot read `verified`: {why}. Send a list of commands, each as text or as \
                 {{\"command\": \"cargo test\", \"exit_code\": 0, \"commit\": \"abc1234\"}}; \
                 leave `exit_code` out if it is not known"
            ))
        })
}

fn verified_command(item: &Value) -> Result<VerifiedCommand, String> {
    let fields = match item {
        Value::String(s) if !s.trim().is_empty() => {
            return Ok(VerifiedCommand {
                command: s.trim().to_string(),
                exit_code: None,
                commit: None,
            })
        }
        Value::Object(fields) => fields,
        other => return Err(format!("`{other}` is not a command")),
    };
    if let Some((key, _)) = fields
        .iter()
        .find(|(k, v)| !v.is_null() && !matches!(k.as_str(), "command" | "exit_code" | "commit"))
    {
        return Err(format!("unknown field `{key}`"));
    }
    let exit_code = match fields.get("exit_code") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let code = match v {
                Value::Number(n) => n.as_i64().and_then(|n| i32::try_from(n).ok()),
                Value::String(s) => s.trim().parse().ok(),
                _ => None,
            };
            Some(code.ok_or_else(|| format!("`exit_code` {v} is not an exit code"))?)
        }
    };
    if !matches!(
        fields.get("commit"),
        None | Some(Value::Null | Value::String(_))
    ) {
        return Err("`commit` is not text".to_string());
    }
    Ok(VerifiedCommand {
        command: opt_str(item, "command").ok_or("`command` is missing")?,
        exit_code,
        commit: opt_str(item, "commit"),
    })
}

fn str_or_int_array(v: &Value, key: &str) -> Vec<String> {
    match v.get(key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Number(n)) => vec![n.to_string()],
        _ => Vec::new(),
    }
}

fn opt_str_array(v: &Value, key: &str) -> Option<Vec<String>> {
    v.get(key).and_then(|x| x.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect()
    })
}

fn resource_definitions() -> Value {
    json!([
        {
            "uri": "parley://brief",
            "name": "Workspace Brief",
            "description": "Current markdown projection of the bounded parley brief (supports optional ?workspace=<path>)",
            "mimeType": "text/markdown"
        },
        {
            "uri": "parley://peers",
            "name": "Active Peers & Claims",
            "description": "JSON list of active and stale agent sessions and their claims",
            "mimeType": "application/json"
        },
        {
            "uri": "parley://messages/unread",
            "name": "Unread Messages",
            "description": "Unread messages after the current agent's read cursor",
            "mimeType": "application/json"
        },
        {
            "uri": "parley://proposals/open",
            "name": "Open & Needs-Human Proposals",
            "description": "Active consensus proposals and deadlocked items awaiting human decision",
            "mimeType": "application/json"
        }
    ])
}

fn task_tool_definition(ws_prop: Value) -> Value {
    let mut props = json!({
        "workspace": ws_prop,
        "action": { "type": "string", "enum": ["upsert", "add", "update", "list", "batch", "sync_github", "note"] },
        "agent_id": { "type": "string" },
        "harness": { "type": "string" },
        "id": { "type": "string" },
        "note": { "type": "string", "description": "Append-only progress note body when action=note" },
        "body": { "type": "string", "description": "Alias for note when action=note" },
        "kind": { "type": "string", "enum": ["task", "request"] },
        "title": { "type": "string" },
        "status": { "type": "string", "enum": ["open", "in_progress", "blocked", "review", "done", "cancelled"] },
        "owner": { "type": "string", "description": "Task owner or list filter (leading @ optional)" },
        "scope": { "type": "array", "items": { "type": "string" } },
        "repro_cmd": { "type": "string" },
        "depends_on": { "type": "array", "items": { "type": "string" } },
        "acceptance": { "type": "string" }
    });
    let extra = json!({
        "doc_refs": { "type": "array", "items": { "type": "string" } },
        "durable": { "type": "boolean" },
        "url": { "type": "string" },
        "head": { "type": "string" },
        "base": { "type": "string" },
        "ci": { "type": "string" },
        "review": { "type": "string" },
        "reviewers": { "type": "array", "items": { "type": "string" } },
        "writer": { "type": "string" },
        "observed_at": { "type": "string", "description": "RFC3339 timestamp of last external observation" },
        "owner_only": { "type": "boolean", "description": "Restrict edits to task owner (and system sync)" },
        "dry_run": { "type": "boolean" },
        "include_done": { "type": "boolean" },
        "updated_since": { "type": "string", "description": "Filter tasks updated since window (e.g. 24h, 7d) or RFC3339 timestamp" },
        "compact": { "type": "boolean", "description": "Return compact task summaries (id, kind, status, owner, title, updated_at)" },
        "limit": { "type": "integer", "description": "Max tasks to return (default 25; pass 0 for unlimited)" },
        "items": { "type": "array", "items": { "type": "object" }, "description": "Task objects for action=batch" }
    });
    if let (Some(dst), Some(src)) = (props.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    json!({
        "name": "parley_task",
        "description": "Create, update, batch-upsert, or list shared tasks and cross-lane change requests.",
        "inputSchema": {
            "type": "object",
            "required": ["action"],
            "properties": props
        }
    })
}

fn tool_definitions() -> Value {
    let mut tools = tool_list();
    for tool in tools.as_array_mut().into_iter().flatten() {
        let takes_text = !matches!(
            tool["name"].as_str(),
            Some("parley_wait" | "parley_board" | "parley_discover")
        );
        if takes_text {
            tool["inputSchema"]["properties"]["allow_secret_like"] = json!({ "type": "boolean" });
        }
    }
    tools
}

fn tool_list() -> Value {
    let ws_prop = json!({
        "type": "string",
        "description": "Optional path to the target project or git worktree (defaults to MCP session root or cwd)."
    });
    Value::Array(vec![
        json!({
            "name": "parley_brief",
            "description": "Join or renew an agent session and retrieve a token-budgeted situational brief (pinned invariants, conflicts, proposals, peers, messages, facts, relevant reference doc pointers, and git reality warnings).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "model": { "type": "string" },
                    "task_id": { "type": "string" },
                    "summary": { "type": "string" },
                    "parent_agent_id": { "type": "string" },
                    "scope": { "type": "array", "items": { "type": "string" } },
                    "mode": { "type": "string", "enum": ["full", "delta"] },
                    "since_seq": { "type": "integer" },
                    "max_tokens": { "type": "integer" },
                    "ack": { "type": "boolean" },
                    "replaces": { "type": "string", "description": "Stopped/expired agent_id this session replaces; reassigns its open tasks and pending handoffs" }
                }
            }
        }),
        json!({
            "name": "parley_claim",
            "description": "Acquire, renew, release, partially carve out, or request release of claims over repo globs, named lanes (`lane:<slug>`), or virtual resources (`resource:<slug>`).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "workspace": ws_prop,
                    "action": { "type": "string", "enum": ["acquire", "check", "release", "release_all", "request_release", "release_part", "accept_release", "decline_release"] },
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "globs": { "type": "array", "items": { "type": "string" } },
                    "mode": { "type": "string", "enum": ["exclusive", "shared"] },
                    "capacity": { "type": "integer", "description": "Pool capacity N for resource:<slug> claims (shared pool up to N holders; extras are queued; a free slot is held for the first of them for 5 minutes)" },
                    "intent": { "type": "string" },
                    "ttl_seconds": { "type": "integer" },
                    "force": { "type": "boolean" },
                    "reason": { "type": "string", "description": "Required when force=true against an active peer claim, or reason for request_release/decline_release" },
                    "strict": { "type": "boolean" },
                    "check_only": { "type": "boolean", "description": "Dry-run check for conflicts and advisories without acquiring a claim" },
                    "override_hold": { "type": "boolean", "description": "Override an active durable hold on a target (holder is notified)" },
                    "ack_expired": { "type": "boolean", "description": "Acknowledge and clear recently expired external-writer advisories matching globs" },
                    "held_by": { "type": "string", "description": "External runner/writer id owning this claim across normal leave" },
                    "claim_id": { "type": "string", "description": "Target claim ID for release, request_release or release_part" },
                    "request_id": { "type": "string", "description": "Release request ID for accept_release or decline_release" },
                    "timeout_seconds": { "type": "integer", "description": "Escalation timeout in seconds for request_release" }
                }
            }
        }),
        task_tool_definition(ws_prop.clone()),
        json!({
            "name": "parley_fact",
            "description": "Record a keyed fact (or batch of facts with action='batch'), automatically superseding prior facts with the same key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "action": { "type": "string", "enum": ["record", "batch"] },
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "key": { "type": "string" },
                    "statement": { "type": "string" },
                    "scope": { "type": "array", "items": { "type": "string" } },
                    "doc_refs": { "type": "array", "items": { "type": "string" } },
                    "pinned": { "type": "boolean" },
                    "evidence": {
                        "type": "object",
                        "properties": {
                            "kind": { "type": "string" },
                            "command": { "type": "string" },
                            "commit": { "type": "string" },
                            "passed": { "type": "boolean" }
                        }
                    },
                    "durable": { "type": "boolean" },
                    "items": { "type": "array", "items": { "type": "object" }, "description": "Fact objects for action=batch" }
                }
            }
        }),
        json!({
            "name": "parley_message",
            "description": "Send a targeted or threaded asynchronous message to @agent, #topic, or #all, or structured-ack seqs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "to": { "type": "array", "items": { "type": "string" }, "description": "Default: agents named at the start of body (`@bob ...`), else the author being replied to, else #all" },
                    "kind": { "type": "string", "enum": ["info", "question", "warning", "request", "blocker", "intent"] },
                    "body": { "type": "string" },
                    "refs": { "type": "array", "items": { "type": "string" } },
                    "thread_id": { "type": "string" },
                    "reply_to": { "type": "string" },
                    "answers": { "type": "string", "description": "Mark a question/request seq or id as answered (sets reply_to)" },
                    "corrects": { "type": "array", "items": { "type": ["string", "integer"] }, "description": "Message id(s) or seq(s) sent by caller that this message corrects" },
                    "retracts": { "type": "array", "items": { "type": ["string", "integer"] }, "description": "Message id(s) or seq(s) sent by caller to mark retracted/ignored" },
                    "ack_seqs": { "type": "array", "items": { "type": "integer" }, "description": "Message seq numbers to structured-ack" },
                    "allow_unknown_recipient": { "type": "boolean", "description": "Allow targeting an agent id that has not joined this store yet" }
                }
            }
        }),
        json!({
            "name": "parley_propose",
            "description": "Create or vote on a structured consensus proposal; auto-escalates to `needs_human` at `max_rounds` or ratifies into a keyed Fact.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "workspace": ws_prop,
                    "action": { "type": "string", "enum": ["create", "vote", "list"] },
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "proposal_id": { "type": "string" },
                    "key": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "scope": { "type": "array", "items": { "type": "string" } },
                    "doc_refs": { "type": "array", "items": { "type": "string" } },
                    "max_rounds": { "type": "integer" },
                    "stance": { "type": "string", "enum": ["agree", "counter", "object"] },
                    "note": { "type": "string" },
                    "escalate": { "type": "boolean" },
                    "ratify": { "type": "boolean", "description": "Settle it. Needs the agreement of an agent other than the author and no objection" },
                    "durable": { "type": "boolean" },
                    "include_closed": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "parley_wait",
            "description": "Block up to timeout_seconds (at most 50 per call; call again to keep waiting) for a peer reply, proposal update, matching claim release (`watch_globs`), or incoming handoff (`on_handoff`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "thread_id": { "type": "string" },
                    "since_seq": { "type": "integer" },
                    "timeout_seconds": { "type": "integer" },
                    "watch_globs": { "type": "array", "items": { "type": "string" } },
                    "on_handoff": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "parley_handoff",
            "description": "Create a structured handoff baton, amend your own pending handoff, accept an existing pending handoff, or dismiss an obsolete one.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "workspace": ws_prop,
                    "action": { "type": "string", "enum": ["create", "amend", "accept", "dismiss"] },
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "handoff_id": { "type": "string" },
                    "to": { "type": "string" },
                    "task_id": { "type": "string" },
                    "summary": { "type": "string" },
                    "changed_files": { "type": "array", "items": { "type": "string" } },
                    "verified": {
                        "type": "array",
                        "description": "Commands you ran and their exit codes; leave exit_code out if unknown",
                        "items": {
                            "type": "object",
                            "properties": {
                                "command": { "type": "string" },
                                "exit_code": { "type": "integer" },
                                "commit": { "type": "string" }
                            },
                            "required": ["command"],
                            "additionalProperties": false
                        }
                    },
                    "remaining": { "type": "array", "items": { "type": "string" } },
                    "risks": { "type": "array", "items": { "type": "string" } },
                    "supersedes": { "type": "string" },
                    "force": { "type": "boolean", "description": "Accept a handoff addressed to another agent; needs `reason`" },
                    "reason": { "type": "string" },
                    "durable": { "type": "boolean" },
                    "allow_unknown_recipient": { "type": "boolean", "description": "Allow targeting an agent id that has not joined this store yet" }
                }
            }
        }),
        json!({
            "name": "parley_board",
            "description": "Compact column-grouped task board with PR/CI/review state, latest notes, age, and unattended flags.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "mine": { "type": "boolean" },
                    "owner": { "type": "string" },
                    "since_seq": { "type": "integer" },
                    "include_unattended_changes": { "type": "boolean", "description": "With since_seq, include open tasks whose owner left, expired, or returned since the cursor" },
                    "limit": { "type": "integer", "description": "Maximum changed tasks to return per incremental page (lossless at sequence boundaries)" },
                    "all": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "parley_act",
            "description": "Record or list external action receipts and planned intents (commit, push, pr-create, pr-merge, pr-edit, branch-delete).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "action": { "type": "string", "enum": ["record", "list"] },
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "kind": { "type": "string" },
                    "target": { "type": "string" },
                    "sha": { "type": "string" },
                    "claim_id": { "type": "string" },
                    "note": { "type": "string" },
                    "by_request": { "type": "string" },
                    "planned": { "type": "boolean" },
                    "limit": { "type": "integer" },
                    "override_hold": { "type": "boolean", "description": "Override an active durable hold on target (holder is notified)" }
                }
            }
        }),
        json!({
            "name": "parley_hold",
            "description": "Set, release, or list durable session-independent holds (\"do not act\") on lanes, tasks, PRs, or file scopes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "action": { "type": "string", "enum": ["set", "release", "list"] },
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "target": { "type": "string", "description": "Hold target (`lane:<slug>`, task id, `pr:<n>`, URL, or path), or hold ID for release" },
                    "hold_id": { "type": "string", "description": "Alias for target when action=release" },
                    "reason": { "type": "string", "description": "Why agents must not act while this hold is active (required for set)" },
                    "until": { "type": "string", "description": "Optional expiry timestamp (RFC3339) or relative duration (`30m`, `4h`, `2d`)" },
                    "all": { "type": "boolean", "description": "Include cleared and expired holds when action=list" }
                }
            }
        }),
        json!({
            "name": "parley_leave",
            "description": "End the current agent session cleanly, release active claims, and optionally update/note a task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "agent_id": { "type": "string" },
                    "harness": { "type": "string" },
                    "summary": { "type": "string" },
                    "keep_claims": { "type": "boolean", "description": "Keep active claims alive on leave" },
                    "final": { "type": "boolean", "description": "Mark this session permanently stopped (not returning) instead of a turn-end leave" },
                    "returning": { "type": "boolean", "description": "Whether the agent expects to return (`false` is equivalent to `final: true`)" },
                    "reason": { "type": "string", "description": "Reason recorded when stopping permanently" },
                    "task_id": { "type": "string", "description": "Optional task ID to update/note before leaving" },
                    "task_status": { "type": "string", "enum": ["open", "in_progress", "blocked", "review", "done", "cancelled"] },
                    "task_note": { "type": "string", "description": "Progress note appended to task_id on leave" }
                }
            }
        }),
        json!({
            "name": "parley_discover",
            "description": "Discover Parley-coordinated repositories near `workspace` (or current working directory) and across the machine registry without initializing new stores.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": ws_prop,
                    "all": { "type": "boolean" }
                }
            }
        }),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_http_host_and_origin_loopback_checks() {
        for ok in [
            "localhost",
            "LOCALHOST:8787",
            "localhost.",
            "127.0.0.1",
            "127.0.0.1:8787",
            "127.1.2.3:1",
            "[::1]",
            "[::1]:8787",
            "::1",
        ] {
            assert!(is_loopback_host_header(ok), "expected loopback host: {ok}");
        }
        for bad in [
            "",
            "evil.example",
            "evil.example:8787",
            "localhost.evil.example",
            "127.0.0.1.evil.example",
            "0.0.0.0:8787",
            "192.168.1.10:8787",
            "[::1]evil",
            "[2001:db8::1]:8787",
            "localhost:notaport",
            "localhost:123456",
        ] {
            assert!(
                !is_loopback_host_header(bad),
                "expected non-loopback host: {bad}"
            );
        }

        for ok in [
            "http://localhost",
            "http://localhost:3000",
            "https://127.0.0.1:8443",
            "http://[::1]:8787",
            "HTTP://LOCALHOST:3000",
        ] {
            assert!(is_loopback_origin(ok), "expected loopback origin: {ok}");
        }
        for bad in [
            "null",
            "",
            "https://evil.example",
            "http://localhost.evil.example",
            "http://evil.example@localhost",
            "http://localhost@evil.example",
            "file://localhost",
            "chrome-extension://abcdef",
            "localhost:3000",
        ] {
            assert!(
                !is_loopback_origin(bad),
                "expected non-loopback origin: {bad}"
            );
        }
    }

    #[test]
    fn test_http_mcp_routes_and_auth() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();

        assert!(constant_time_eq("secret-1", "secret-1"));
        assert!(!constant_time_eq("secret-1", "secret-2"));
        assert!(!constant_time_eq("secret-1", "secret"));

        let mut state = McpSessionState::new(cwd, Some("http-unit"), Some("other"), "http");
        let init_res = handle_request(
            &mut state,
            None,
            "initialize",
            json!({ "protocolVersion": "2024-11-05" }),
        )
        .unwrap();
        assert_eq!(init_res["serverInfo"]["name"], "parley");

        let tools_res = handle_request(&mut state, None, "tools/list", json!({})).unwrap();
        assert!(tools_res["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "parley_brief"));
    }
}
