use crate::config::{load_global_harness_profiles, Config, HarnessProfileConfig};
use crate::error::AppError;
use crate::identity::normalize_harness;
use crate::model::{HarnessCapabilityInfo, Worker};
use crate::registry::resolve_registry_home;
use crate::util::atomic_write;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct ResolvedDriver {
    pub harness: String,
    pub available: bool,
    /// `"cli"` | `"custom"` | `"queued"`
    pub mode: String,
    pub bin_path: Option<String>,
    pub profile: HarnessProfileConfig,
}

#[derive(Debug, Clone)]
pub struct TurnOutcome {
    pub success: bool,
    pub native_session_id: Option<String>,
    pub output: String,
    pub error: Option<String>,
}

fn builtin_profiles() -> BTreeMap<String, HarnessProfileConfig> {
    let mut map = BTreeMap::new();
    map.insert(
        "claude-code".to_string(),
        HarnessProfileConfig {
            bin: Some("claude".to_string()),
            capabilities: vec![
                "architecture".into(),
                "debugging".into(),
                "code-review".into(),
                "rust".into(),
                "planning".into(),
            ],
            default_model: None,
            default_permission_mode: Some("acceptEdits".into()),
            spawn_args: Vec::new(),
            resume_args: Vec::new(),
            notes: Some("Headless `claude -p --output-format json` + `--resume`".into()),
        },
    );
    map.insert(
        "codex".to_string(),
        HarnessProfileConfig {
            bin: Some("codex".to_string()),
            capabilities: vec![
                "fast-implementation".into(),
                "tests".into(),
                "refactoring".into(),
                "parallel-worktrees".into(),
            ],
            default_model: None,
            default_permission_mode: Some("workspace-write".into()),
            spawn_args: Vec::new(),
            resume_args: Vec::new(),
            notes: Some("Headless `codex exec --json` + `codex exec resume --json`".into()),
        },
    );
    map.insert(
        "antigravity".to_string(),
        HarnessProfileConfig {
            bin: Some("agy".to_string()),
            capabilities: vec![
                "research".into(),
                "design".into(),
                "browser-qa".into(),
                "ui".into(),
                "orchestration".into(),
            ],
            default_model: None,
            default_permission_mode: None,
            spawn_args: Vec::new(),
            resume_args: Vec::new(),
            notes: Some(
                "Uses `agy` CLI if installed, otherwise queues Parley request+message for interactive Antigravity session"
                    .into(),
            ),
        },
    );
    map.insert(
        "cursor".to_string(),
        HarnessProfileConfig {
            bin: Some("cursor-agent".to_string()),
            capabilities: vec!["ide-edits".into(), "ui".into(), "frontend".into()],
            default_model: None,
            default_permission_mode: None,
            spawn_args: Vec::new(),
            resume_args: Vec::new(),
            notes: Some(
                "Uses `cursor-agent` if installed, otherwise queues Parley request+message".into(),
            ),
        },
    );
    map
}

fn merge_profile(base: &mut HarnessProfileConfig, overlay: &HarnessProfileConfig) {
    if overlay.bin.is_some() {
        base.bin = overlay.bin.clone();
    }
    if !overlay.capabilities.is_empty() {
        base.capabilities = overlay.capabilities.clone();
    }
    if overlay.default_model.is_some() {
        base.default_model = overlay.default_model.clone();
    }
    if overlay.default_permission_mode.is_some() {
        base.default_permission_mode = overlay.default_permission_mode.clone();
    }
    if !overlay.spawn_args.is_empty() {
        base.spawn_args = overlay.spawn_args.clone();
    }
    if !overlay.resume_args.is_empty() {
        base.resume_args = overlay.resume_args.clone();
    }
    if overlay.notes.is_some() {
        base.notes = overlay.notes.clone();
    }
}

pub fn merged_profiles(cfg: &Config) -> BTreeMap<String, HarnessProfileConfig> {
    let mut map = builtin_profiles();
    for (k, v) in load_global_harness_profiles(None) {
        let norm = normalize_harness(Some(&k));
        merge_profile(map.entry(norm).or_default(), &v);
    }
    for (k, v) in &cfg.harnesses {
        let norm = normalize_harness(Some(k));
        merge_profile(map.entry(norm).or_default(), v);
    }
    map
}

pub fn resolve_bin_path(bin: &str) -> Option<String> {
    let trimmed = bin.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if trimmed.contains('/') || trimmed.contains('\\') {
        return p.is_file().then(|| trimmed.to_string());
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join(trimmed);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    if let Some(home) = resolve_registry_home(None) {
        let local_candidate = home.join(".local").join("bin").join(trimmed);
        if local_candidate.is_file() {
            return Some(local_candidate.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn resolve_driver(cfg: &Config, harness: &str) -> ResolvedDriver {
    let norm = normalize_harness(Some(harness));
    let profiles = merged_profiles(cfg);
    let profile = profiles.get(&norm).cloned().unwrap_or_default();
    let bin_path = profile.bin.as_deref().and_then(resolve_bin_path);
    let has_custom = !profile.spawn_args.is_empty();
    let supports_builtin_cli = matches!(norm.as_str(), "claude-code" | "codex");

    let (available, mode) = if has_custom && bin_path.is_some() {
        (true, "custom".to_string())
    } else if supports_builtin_cli && bin_path.is_some() {
        (true, "cli".to_string())
    } else {
        (false, "queued".to_string())
    };

    ResolvedDriver {
        harness: norm,
        available,
        mode,
        bin_path,
        profile,
    }
}

pub fn list_harness_capabilities(cfg: &Config) -> Vec<HarnessCapabilityInfo> {
    merged_profiles(cfg)
        .into_keys()
        .map(|name| {
            let drv = resolve_driver(cfg, &name);
            HarnessCapabilityInfo {
                harness: drv.harness,
                available: drv.available,
                mode: drv.mode,
                bin_path: drv.bin_path,
                capabilities: drv.profile.capabilities,
                default_model: drv.profile.default_model,
                notes: drv.profile.notes,
            }
        })
        .collect()
}

/// Selects the highest-scoring harness matching `capability` (preferring locally executable CLI/custom drivers).
pub fn select_harness_for_capability(cfg: &Config, capability: &str) -> Result<String, AppError> {
    let needle = capability.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Err(AppError::InvalidInput(
            "`capability` cannot be empty".into(),
        ));
    }
    let infos = list_harness_capabilities(cfg);
    let mut best: Option<(i32, String)> = None;
    for info in &infos {
        let mut match_score = 0i32;
        if info.harness.to_ascii_lowercase() == needle {
            match_score += 20;
        }
        for cap in &info.capabilities {
            let lc = cap.to_ascii_lowercase();
            if lc == needle {
                match_score += 15;
            } else if lc.contains(&needle) || needle.contains(&lc) {
                match_score += 8;
            }
        }
        if info
            .notes
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(&needle))
        {
            match_score += 3;
        }
        if match_score == 0 {
            continue;
        }
        let total_score = match_score + if info.available { 100 } else { 0 };
        match &best {
            Some((cur_score, cur_name))
                if (*cur_score > total_score)
                    || (*cur_score == total_score && *cur_name <= info.harness) => {}
            _ => best = Some((total_score, info.harness.clone())),
        }
    }

    best.map(|(_, h)| h).ok_or_else(|| {
        let avail: Vec<String> = infos
            .iter()
            .map(|i| format!("{} [{}]", i.harness, i.capabilities.join(", ")))
            .collect();
        AppError::InvalidInput(format!(
            "no harness advertises capability `{capability}`; available: {}",
            avail.join("; ")
        ))
    })
}

pub fn build_worker_prompt(worker: &Worker, user_prompt: &str, is_first_turn: bool) -> String {
    if is_first_turn {
        let task_part = worker
            .task_id
            .as_deref()
            .map(|t| format!(", task `{t}`"))
            .unwrap_or_default();
        format!(
            "[Parley cross-harness delegation: you are agent `{}` ({}) delegated by `{}` on thread `{}` in `{}`{task_part}.]\n\
             [Use `parley_brief` (`parley brief`) on start, `parley_claim` before edits, `parley_message` on thread `{}` for questions, and `parley_handoff` / `parley_leave` when finished.]\n\n\
             {user_prompt}",
            worker.agent_id,
            worker.harness,
            worker.parent_agent_id,
            worker.thread_id,
            worker.workspace,
            worker.thread_id
        )
    } else {
        format!(
            "[Parley follow-up on thread `{}` from `@{}`]\n\n{user_prompt}",
            worker.thread_id, worker.parent_agent_id
        )
    }
}

pub fn parse_claude_json(stdout: &str) -> (Option<String>, String) {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return (None, String::new());
    }
    let parsed: Option<Value> = serde_json::from_str(trimmed).ok().or_else(|| {
        trimmed
            .lines()
            .rev()
            .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
    });
    if let Some(val) = parsed {
        let sid = val
            .get("session_id")
            .or_else(|| val.get("sessionId"))
            .or_else(|| val.get("thread_id"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let text = val
            .get("result")
            .or_else(|| val.get("output"))
            .or_else(|| val.get("text"))
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| trimmed.to_string());
        (sid, text)
    } else {
        (None, trimmed.to_string())
    }
}

pub fn parse_codex_jsonl(stdout: &str) -> (Option<String>, String) {
    let mut sid: Option<String> = None;
    let mut messages: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        if let Some(tid) = val
            .get("thread_id")
            .or_else(|| val.get("session_id"))
            .and_then(|v| v.as_str())
        {
            sid = Some(tid.to_string());
        }
        if val.get("type").and_then(|v| v.as_str()) == Some("item.completed") {
            if let Some(item) = val.get("item") {
                if item.get("type").and_then(|v| v.as_str()) == Some("agent_message") {
                    if let Some(txt) = item.get("text").and_then(|v| v.as_str()) {
                        messages.push(txt.to_string());
                    }
                }
            }
        } else if let Some(txt) = val.get("result").and_then(|v| v.as_str()) {
            messages.push(txt.to_string());
        }
    }
    let output = messages.pop().unwrap_or_else(|| stdout.trim().to_string());
    (sid, output)
}

fn expand_template_tokens(
    tokens: &[String],
    worker: &Worker,
    prompt: &str,
    session_id: Option<&str>,
) -> Vec<String> {
    let model = worker.model.as_deref().unwrap_or("");
    let sid = session_id.unwrap_or("");
    tokens
        .iter()
        .map(|t| {
            t.replace("{workspace}", &worker.workspace)
                .replace("{prompt}", prompt)
                .replace("{session_id}", sid)
                .replace("{model}", model)
                .replace("{agent_id}", &worker.agent_id)
                .replace("{thread_id}", &worker.thread_id)
        })
        .collect()
}

pub fn execute_worker_turn(
    worker: &Worker,
    cfg: &Config,
    store_dir: &Path,
    prompt: &str,
    is_resume: bool,
) -> TurnOutcome {
    let drv = resolve_driver(cfg, &worker.harness);
    let Some(bin_path) = drv.bin_path else {
        return TurnOutcome {
            success: false,
            native_session_id: worker.native_session_id.clone(),
            output: String::new(),
            error: Some(format!(
                "harness `{}` CLI executable not found on this host",
                worker.harness
            )),
        };
    };

    let mut cmd = Command::new(&bin_path);
    cmd.current_dir(&worker.workspace);
    cmd.env("PARLEY_AGENT_ID", &worker.agent_id);
    cmd.env("PARLEY_HARNESS", &worker.harness);
    cmd.env("PARLEY_PARENT_AGENT_ID", &worker.parent_agent_id);
    cmd.env("PARLEY_THREAD_ID", &worker.thread_id);
    cmd.env("PARLEY_DIR", store_dir);

    if !drv.profile.spawn_args.is_empty() {
        let template = if is_resume
            && worker.native_session_id.is_some()
            && !drv.profile.resume_args.is_empty()
        {
            &drv.profile.resume_args
        } else {
            &drv.profile.spawn_args
        };
        cmd.args(expand_template_tokens(
            template,
            worker,
            prompt,
            worker.native_session_id.as_deref(),
        ));
    } else if drv.harness == "claude-code" {
        cmd.env_remove("CLAUDECODE");
        cmd.env_remove("CLAUDE_CODE_ENTRYPOINT");
        cmd.args(["-p", "--output-format", "json"]);
        if is_resume {
            if let Some(ref sid) = worker.native_session_id {
                cmd.args(["--resume", sid]);
            }
        }
        if let Some(m) = worker.model.as_ref().or(drv.profile.default_model.as_ref()) {
            cmd.args(["--model", m]);
        }
        if let Some(perm) = worker
            .permission_mode
            .as_ref()
            .or(drv.profile.default_permission_mode.as_ref())
        {
            cmd.args(["--permission-mode", perm]);
        }
        cmd.arg(prompt);
    } else if drv.harness == "codex" {
        let sandbox = worker
            .permission_mode
            .as_deref()
            .or(drv.profile.default_permission_mode.as_deref())
            .unwrap_or("workspace-write");
        if is_resume {
            if let Some(ref sid) = worker.native_session_id {
                cmd.args(["exec", "resume", "--json"]);
                if let Some(m) = worker.model.as_ref().or(drv.profile.default_model.as_ref()) {
                    cmd.args(["--model", m]);
                }
                cmd.args([sid, prompt]);
            } else {
                cmd.args(["exec", "--json", "-C", &worker.workspace, "-s", sandbox]);
                if let Some(m) = worker.model.as_ref().or(drv.profile.default_model.as_ref()) {
                    cmd.args(["--model", m]);
                }
                cmd.arg(prompt);
            }
        } else {
            cmd.args(["exec", "--json", "-C", &worker.workspace, "-s", sandbox]);
            if let Some(m) = worker.model.as_ref().or(drv.profile.default_model.as_ref()) {
                cmd.args(["--model", m]);
            }
            cmd.arg(prompt);
        }
    } else {
        cmd.arg(prompt);
    }

    match cmd.output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let (parsed_sid, text) = if drv.harness == "codex" {
                parse_codex_jsonl(&stdout)
            } else if drv.harness == "claude-code" {
                parse_claude_json(&stdout)
            } else {
                let (sid_json, txt_json) = parse_claude_json(&stdout);
                if sid_json.is_some() {
                    (sid_json, txt_json)
                } else {
                    parse_codex_jsonl(&stdout)
                }
            };
            let native_session_id = parsed_sid.or_else(|| worker.native_session_id.clone());
            if out.status.success() {
                let final_out = if text.is_empty() {
                    "(completed with empty output)".to_string()
                } else {
                    text
                };
                TurnOutcome {
                    success: true,
                    native_session_id,
                    output: final_out,
                    error: None,
                }
            } else {
                let err_msg = if !stderr.trim().is_empty() {
                    stderr.trim().to_string()
                } else if !text.trim().is_empty() {
                    text.trim().to_string()
                } else {
                    format!("exited with status {}", out.status)
                };
                TurnOutcome {
                    success: false,
                    native_session_id,
                    output: text,
                    error: Some(err_msg),
                }
            }
        }
        Err(e) => TurnOutcome {
            success: false,
            native_session_id: worker.native_session_id.clone(),
            output: String::new(),
            error: Some(format!("failed to execute `{bin_path}`: {e}")),
        },
    }
}

pub fn spawn_detached_runner(
    store_dir: &Path,
    config_dir: Option<&Path>,
    worker: &Worker,
    prompt: &str,
    is_resume: bool,
) -> Result<u32, AppError> {
    let workers_dir = store_dir.join("workers");
    std::fs::create_dir_all(&workers_dir)?;
    let prompt_file = workers_dir.join(format!("{}.prompt.txt", worker.id));
    atomic_write(&prompt_file, prompt.as_bytes())?;

    let log_path = workers_dir.join(format!("{}.log", worker.agent_id));
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let err_file = log_file.try_clone()?;

    let exe = std::env::current_exe().map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
    let mut cmd = Command::new(exe);
    cmd.args([
        "--store",
        store_dir.to_string_lossy().as_ref(),
        "_worker-run",
        "--worker-id",
        &worker.id,
        "--prompt-file",
        prompt_file.to_string_lossy().as_ref(),
    ]);
    if let Some(dir) = config_dir {
        cmd.args(["--config-dir", dir.to_string_lossy().as_ref()]);
    }
    if is_resume {
        cmd.arg("--resume");
    }
    cmd.current_dir(&worker.workspace);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::from(log_file));
    cmd.stderr(Stdio::from(err_file));

    let child = cmd.spawn().map_err(|e| {
        AppError::Internal(anyhow::anyhow!(
            "failed to spawn detached worker runner: {e}"
        ))
    })?;
    Ok(child.id())
}

pub fn terminate_pid(pid: u32) {
    let _ = Command::new("/bin/kill")
        .args(["-TERM", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn create_isolated_worktree(repo_root: &Path, branch: &str) -> Result<PathBuf, AppError> {
    let slug: String = branch
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let repo_name = repo_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo");
    let parent = repo_root.parent().unwrap_or(repo_root);
    let target = parent.join(format!("{repo_name}-{}", slug.trim_matches('-')));
    if target.is_dir() {
        return Ok(std::fs::canonicalize(&target).unwrap_or(target));
    }

    let try_new = Command::new("git")
        .args([
            "-C",
            repo_root.to_string_lossy().as_ref(),
            "worktree",
            "add",
            "-b",
            branch,
            target.to_string_lossy().as_ref(),
        ])
        .output()?;
    if try_new.status.success() {
        return Ok(std::fs::canonicalize(&target).unwrap_or(target));
    }
    let try_existing = Command::new("git")
        .args([
            "-C",
            repo_root.to_string_lossy().as_ref(),
            "worktree",
            "add",
            target.to_string_lossy().as_ref(),
            branch,
        ])
        .output()?;
    if try_existing.status.success() {
        return Ok(std::fs::canonicalize(&target).unwrap_or(target));
    }
    Err(AppError::InvalidInput(format!(
        "git worktree add failed for branch `{branch}`: {}",
        String::from_utf8_lossy(&try_existing.stderr).trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_claude_json_and_codex_jsonl() {
        let claude_out = r#"{"type":"result","session_id":"sess-claude-123","result":"Implemented fix cleanly"}"#;
        let (sid, txt) = parse_claude_json(claude_out);
        assert_eq!(sid.as_deref(), Some("sess-claude-123"));
        assert_eq!(txt, "Implemented fix cleanly");

        let codex_out = concat!(
            "{\"type\":\"thread.started\",\"thread_id\":\"th-codex-987\"}\n",
            "{\"type\":\"turn.started\"}\n",
            "{\"type\":\"item.completed\",\"item\":{\"id\":\"i1\",\"type\":\"agent_message\",\"text\":\"Added tests and verified\"}}\n"
        );
        let (tid, msg) = parse_codex_jsonl(codex_out);
        assert_eq!(tid.as_deref(), Some("th-codex-987"));
        assert_eq!(msg, "Added tests and verified");
    }

    #[test]
    fn test_select_harness_for_capability() {
        let mut cfg = Config::default();
        cfg.harnesses.insert(
            "custom-rust".into(),
            HarnessProfileConfig {
                bin: Some("/bin/echo".into()),
                capabilities: vec!["rust-specialists".into()],
                spawn_args: vec!["{prompt}".into()],
                ..HarnessProfileConfig::default()
            },
        );
        let chosen = select_harness_for_capability(&cfg, "rust-specialists").unwrap();
        assert_eq!(chosen, "custom-rust");
        assert!(select_harness_for_capability(&cfg, "nonexistent-skill-xyz").is_err());
    }
}
