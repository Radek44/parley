use crate::error::AppError;
use crate::util::atomic_write;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedIdentity {
    agent_id: String,
    harness: String,
    worktree: String,
}

/// Sanitizes an arbitrary string into a lowercase slug `[a-z0-9-]`.
fn slugify(input: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "ws".to_string()
    } else {
        out
    }
}

pub(crate) fn short_hash(input: &str, len: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let hex_str = hex::encode(hasher.finalize());
    hex_str.chars().take(len).collect()
}

/// Normalizes harness identifier into canonical form from `docs/PROTOCOL.md`.
pub fn normalize_harness(raw: Option<&str>) -> String {
    let Some(s) = raw else {
        return "other".to_string();
    };
    let lower = s.trim().to_ascii_lowercase();
    match lower.as_str() {
        "claude" | "claude-code" | "claudecode" => "claude-code".to_string(),
        "codex" | "codex-cli" | "codex-cloud" => "codex".to_string(),
        "antigravity" | "agy" => "antigravity".to_string(),
        "cursor" => "cursor".to_string(),
        "gemini" | "gemini-cli" => "gemini-cli".to_string(),
        "opencode" => "opencode".to_string(),
        "human" | "user" => "human".to_string(),
        "" => "other".to_string(),
        other => slugify(other, 24),
    }
}

/// Maps an MCP `initialize` `clientInfo.name` to a harness. Only well-known client
/// families are mapped; unknown clients return `None` so they fall back to `other`
/// instead of minting a new harness per client build.
pub fn harness_from_client_name(name: &str) -> Option<String> {
    let lower = name.trim().to_ascii_lowercase();
    let family = [
        ("claude", "claude-code"),
        ("codex", "codex"),
        ("antigravity", "antigravity"),
        ("cursor", "cursor"),
        ("gemini", "gemini-cli"),
        ("opencode", "opencode"),
    ]
    .into_iter()
    .find(|(needle, _)| lower.contains(needle))?;
    Some(family.1.to_string())
}

/// Detects the calling harness from the process environment when `--harness`
/// was not passed. `PARLEY_HARNESS` wins; otherwise only markers we have verified
/// are used (Claude Code exports `CLAUDECODE=1` to tool subprocesses).
pub fn detect_harness_from_env() -> Option<String> {
    let non_empty = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    if let Some(h) = non_empty("PARLEY_HARNESS") {
        return Some(normalize_harness(Some(&h)));
    }
    if non_empty("CLAUDECODE").is_some() || non_empty("CLAUDE_CODE_ENTRYPOINT").is_some() {
        return Some("claude-code".to_string());
    }
    None
}

/// Claude Code tells hooks and shell commands its process id since this version. Without it
/// they can't be matched with the window's MCP server, so older versions share one identity.
const CLAUDE_WINDOW_VERSION: [u32; 3] = [2, 1, 214];

/// The Claude Code window a call comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub pid: u32,
    pub session: String,
    /// Told by the window's MCP server, which knows only the session it was started with.
    pub from_server: bool,
}

impl Window {
    fn session_from_env() -> Option<String> {
        std::env::var("CLAUDE_CODE_SESSION_ID")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// The window of a hook or shell command.
    pub fn from_env() -> Option<Self> {
        let pid = std::env::var("CLAUDE_PID").ok()?.trim().parse().ok()?;
        Some(Self {
            pid,
            session: Self::session_from_env()?,
            from_server: false,
        })
    }

    /// The window that started this stdio MCP server, from the `clientInfo` it introduced
    /// itself with. `CLAUDE_PID` does not count here: a server gets it only by inheritance,
    /// from a window further up.
    pub fn from_mcp_client(name: &str, version: &str) -> Option<Self> {
        if harness_from_client_name(name).as_deref() != Some("claude-code") {
            return None;
        }
        let numbers: Vec<u32> = version
            .split(['.', '-', '+'])
            .map_while(|part| part.parse().ok())
            .collect();
        if numbers.len() >= 3 && numbers[..3] < CLAUDE_WINDOW_VERSION[..] {
            return None;
        }
        #[cfg(unix)]
        {
            Some(Self {
                pid: std::os::unix::process::parent_id(),
                session: Self::session_from_env()?,
                from_server: true,
            })
        }
        #[cfg(not(unix))]
        None
    }
}

/// Names one checkout and harness: the file name of its persisted identity.
pub fn identity_scope(harness: &str, worktree: &Path) -> String {
    let wt_canon = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    let wt_hash = short_hash(&wt_canon.to_string_lossy(), 8);
    format!("{wt_hash}-{}", normalize_harness(Some(harness)))
}

/// Resolves `agent_id` following the precedence in `docs/HARNESS_INTEGRATION.md`:
/// 1. Explicit `--agent` / `agent_id`
/// 2. `PARLEY_AGENT_ID` env var
/// 3. Persisted identity file `<store_dir>/identities/<worktree_hash>-<harness>.json`
/// 4. Deterministic fallback `<harness>-<worktree_slug>-<short_hash>` (persisted on first use)
///
/// This is one id per checkout and harness. `Engine::identity` gives further windows of the
/// same harness an id of their own.
pub fn resolve_agent_id(
    explicit: Option<&str>,
    harness: &str,
    worktree: &Path,
    store_dir: &Path,
) -> Result<String, AppError> {
    if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(id.to_string());
    }
    if let Ok(env_id) = std::env::var("PARLEY_AGENT_ID") {
        let trimmed = env_id.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    let norm_harness = normalize_harness(Some(harness));
    let wt_canon = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    let wt_str = wt_canon.to_string_lossy().into_owned();
    let wt_slug = wt_canon
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| slugify(s, 14))
        .unwrap_or_else(|| "repo".to_string());

    let id_file = store_dir
        .join("identities")
        .join(format!("{}.json", identity_scope(&norm_harness, &wt_canon)));

    if id_file.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&id_file) {
            if let Ok(parsed) = serde_json::from_str::<PersistedIdentity>(&raw) {
                if !parsed.agent_id.trim().is_empty() {
                    return Ok(parsed.agent_id);
                }
            }
        }
    }

    let suffix = short_hash(&format!("{wt_str}:{norm_harness}"), 4);
    let generated = format!("{norm_harness}-{wt_slug}-{suffix}");

    let record = PersistedIdentity {
        agent_id: generated.clone(),
        harness: norm_harness,
        worktree: wt_str,
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&record) {
        let _ = atomic_write(&id_file, &bytes);
    }

    Ok(generated)
}

#[cfg(test)]
mod tests {
    #[test]
    fn client_names_map_to_harness_families() {
        use super::harness_from_client_name as h;
        assert_eq!(h("claude-code").as_deref(), Some("claude-code"));
        assert_eq!(h("Claude Desktop").as_deref(), Some("claude-code"));
        assert_eq!(h("codex-mcp-client").as_deref(), Some("codex"));
        assert_eq!(h("cursor-vscode").as_deref(), Some("cursor"));
        assert_eq!(h("Antigravity").as_deref(), Some("antigravity"));
        assert_eq!(h("mcp-inspector"), None);
    }

    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_resolve_agent_id_deterministic_and_persisted() {
        let tmp = TempDir::new().unwrap();
        let store = tmp.path().join("store");
        let wt = tmp.path().join("my-repo-wt");
        std::fs::create_dir_all(&wt).unwrap();

        let id1 = resolve_agent_id(None, "codex", &wt, &store).unwrap();
        let id2 = resolve_agent_id(None, "codex", &wt, &store).unwrap();
        assert_eq!(id1, id2);
        assert!(id1.starts_with("codex-my-repo-wt-"));

        let explicit = resolve_agent_id(Some("custom-agent"), "codex", &wt, &store).unwrap();
        assert_eq!(explicit, "custom-agent");
    }
}
