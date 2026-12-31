use crate::config::Config;
use crate::error::AppError;
use crate::model::{Fact, FactEvidence, Handoff, Proposal, ProposalVote, Task, VerifiedCommand};
use crate::security::{check_record, guard_text};
use crate::store::{FactRecordRequest, HandoffCreateRequest, Store, TaskUpsertRequest};
use crate::util::{atomic_write, is_link};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
struct DecisionFrontmatter {
    id: String,
    key: String,
    #[serde(default)]
    scope: Vec<String>,
    #[serde(default)]
    doc_refs: Vec<String>,
    #[serde(default)]
    pinned: bool,
    author: String,
    created_at: String,
    #[serde(default)]
    supersedes: Option<String>,
    #[serde(default)]
    evidence: Option<FactEvidence>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TaskFrontmatter {
    id: String,
    #[serde(default = "default_task_kind")]
    kind: String,
    title: String,
    status: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    scope: Vec<String>,
    #[serde(default)]
    repro_cmd: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    doc_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ci: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    owner_only: bool,
    updated_at: String,
    updated_by: String,
}

fn default_task_kind() -> String {
    "task".to_string()
}

#[derive(Debug, Serialize, Deserialize)]
struct HandoffFrontmatter {
    id: String,
    from: String,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    status: String,
    created_at: String,
    #[serde(default)]
    changed_files: Vec<String>,
    #[serde(default)]
    verified: Vec<VerifiedCommand>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProposalFrontmatter {
    id: String,
    #[serde(default)]
    key: Option<String>,
    title: String,
    author: String,
    thread_id: String,
    #[serde(default)]
    scope: Vec<String>,
    #[serde(default)]
    doc_refs: Vec<String>,
    #[serde(default)]
    votes: Vec<ProposalVote>,
    round: u32,
    max_rounds: u32,
    status: String,
    created_at: String,
    updated_at: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn slug_for_filename(input: &str) -> String {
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
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

/// The file name for the record that calls itself `own` in its `field`. Different keys can have
/// the same plain name (`api.dates`, `api-dates`): the first keeps it, and the others get a
/// short ending, so that no record replaces another one.
fn record_name(repo_root: &Path, subdir: &str, field: &str, own: &str) -> String {
    let dir = repo_root.join(".parley").join(subdir);
    let key_in = |path: &Path| -> Option<String> {
        let raw = String::from_utf8(std::fs::read(path).ok()?).ok()?;
        let fields: serde_yaml::Value = serde_yaml::from_str(split_frontmatter(&raw)?.0).ok()?;
        Some(fields.get(field)?.as_str()?.to_string())
    };
    // `None` when there is no such file. One that can't be read as a record isn't ours.
    let is_own = |name: &str| -> Option<bool> {
        let path = dir.join(format!("{name}.md"));
        let is_file = std::fs::symlink_metadata(&path).ok()?.is_file();
        is_file.then(|| key_in(&path).as_deref() == Some(own))
    };
    let plain = slug_for_filename(own);
    let with_ending = format!("{plain}-{}", &sha256_hex(own.as_bytes())[..8]);
    if is_own(&with_ending) == Some(true) || is_own(&plain) == Some(false) {
        with_ending
    } else {
        plain
    }
}

/// Record ids become file names, so only plain names are accepted.
fn is_plain_record_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 220
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Writes `<repo_root>/.parley/<subdir>/<name>.md`. Refuses names that are not
/// plain and any link on the way, so records always stay inside the repository.
fn write_record_file(
    repo_root: &Path,
    subdir: &str,
    name: &str,
    content: &str,
    config: &Config,
) -> Result<(String, PathBuf), AppError> {
    if !is_plain_record_id(name) {
        return Err(AppError::InvalidInput(format!(
            "`{name}` can't be used as a record file name (letters, digits, `-`, `_` and `.` only)"
        )));
    }
    let rel_path = format!(".parley/{subdir}/{name}.md");
    for part in [
        ".parley".to_string(),
        format!(".parley/{subdir}"),
        rel_path.clone(),
    ] {
        if is_link(&repo_root.join(&part)) {
            return Err(AppError::InvalidInput(format!(
                "`{part}` is a link; durable records are only written to real files and folders \
                 inside the repository"
            )));
        }
    }
    let abs_path = repo_root.join(&rel_path);
    let before = std::fs::read_to_string(&abs_path).unwrap_or_default();
    check_record(content, &before, &config.security)?;
    atomic_write(&abs_path, content.as_bytes())?;
    Ok((rel_path, abs_path))
}

fn split_frontmatter(raw: &str) -> Option<(&str, &str)> {
    let rest = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))?;
    if let Some(idx) = rest.find("\n---\n") {
        Some((&rest[..idx], &rest[idx + 5..]))
    } else if let Some(idx) = rest.find("\r\n---\r\n") {
        Some((&rest[..idx], &rest[idx + 7..]))
    } else if let Some(idx) = rest.find("\n---") {
        let after = &rest[idx + 4..];
        if after.trim().is_empty() {
            Some((&rest[..idx], ""))
        } else {
            None
        }
    } else {
        None
    }
}

/// Scans `<repo_root>/.parley/{decisions,tasks,handoffs,proposals}/*.md` and ingests any new or modified files.
pub fn ingest_durable(store: &Store, repo_root: &Path) -> Result<usize, AppError> {
    let durable_root = repo_root.join(".parley");
    if is_link(&durable_root) || !durable_root.is_dir() {
        return Ok(0);
    }
    let mut count = 0usize;

    for (subdir, kind) in [
        ("decisions", "decision"),
        ("tasks", "task"),
        ("handoffs", "handoff"),
        ("proposals", "proposal"),
    ] {
        let dir = durable_root.join(subdir);
        if is_link(&dir) || !dir.is_dir() {
            continue;
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
            .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
            .collect();
        entries.sort();

        for path in entries {
            let rel_path = format!(
                ".parley/{subdir}/{}",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("")
            );
            let bytes = std::fs::read(&path)?;
            let hash = sha256_hex(&bytes);
            if store.get_durable_ingest_hash(&rel_path)?.as_deref() == Some(hash.as_str()) {
                continue;
            }

            let raw = String::from_utf8_lossy(&bytes);
            let Some((yaml_str, body)) = split_frontmatter(&raw) else {
                continue;
            };

            match kind {
                "decision" => {
                    if let Ok(fm) = serde_yaml::from_str::<DecisionFrontmatter>(yaml_str) {
                        if !is_plain_record_id(&fm.id) {
                            continue;
                        }
                        let stmt = body.trim().to_string();
                        if !stmt.is_empty() {
                            store.record_fact(
                                FactRecordRequest {
                                    id: Some(fm.id),
                                    key: fm.key,
                                    statement: stmt,
                                    scope: fm.scope,
                                    evidence: fm.evidence,
                                    doc_refs: fm.doc_refs,
                                    pinned: fm.pinned,
                                    author: fm.author,
                                    durable: true,
                                    created_at: Some(fm.created_at),
                                    allow_secret_like: true,
                                },
                                Some(repo_root),
                            )?;
                            store.set_durable_ingest_hash(&rel_path, &hash)?;
                            store.append_event(
                                "system",
                                "durable.ingested",
                                None,
                                &serde_json::json!({ "path": rel_path, "kind": "decision" }),
                            )?;
                            count += 1;
                        }
                    }
                }
                "task" => {
                    if let Ok(fm) = serde_yaml::from_str::<TaskFrontmatter>(yaml_str) {
                        let acceptance = body
                            .trim()
                            .strip_prefix("Acceptance:")
                            .map(|s| s.trim().to_string())
                            .or_else(|| {
                                let t = body.trim();
                                if t.is_empty() {
                                    None
                                } else {
                                    Some(t.to_string())
                                }
                            });
                        store.upsert_task(
                            TaskUpsertRequest {
                                id: Some(fm.id),
                                kind: Some(fm.kind),
                                title: Some(fm.title),
                                status: Some(fm.status),
                                owner: fm.owner,
                                scope: Some(fm.scope),
                                repro_cmd: fm.repro_cmd,
                                depends_on: Some(fm.depends_on),
                                acceptance,
                                doc_refs: Some(fm.doc_refs),
                                durable: Some(true),
                                url: fm.url,
                                head: fm.head,
                                base: fm.base,
                                ci: fm.ci,
                                review: fm.review,
                                reviewers: (!fm.reviewers.is_empty()).then_some(fm.reviewers),
                                writer: fm.writer,
                                observed_at: fm.observed_at,
                                owner_only: fm.owner_only.then_some(true),
                                updated_by: fm.updated_by,
                                allow_secret_like: true,
                                note: None,
                            },
                            Some(repo_root),
                        )?;
                        store.set_durable_ingest_hash(&rel_path, &hash)?;
                        store.append_event(
                            "system",
                            "durable.ingested",
                            None,
                            &serde_json::json!({ "path": rel_path, "kind": "task" }),
                        )?;
                        count += 1;
                    }
                }
                "handoff" => {
                    if let Ok(fm) = serde_yaml::from_str::<HandoffFrontmatter>(yaml_str) {
                        if !is_plain_record_id(&fm.id) {
                            continue;
                        }
                        let (summary, remaining, risks) = parse_handoff_sections(body);
                        if !summary.is_empty() {
                            store.create_handoff(
                                HandoffCreateRequest {
                                    id: Some(fm.id),
                                    from: fm.from,
                                    to: fm.to,
                                    task_id: fm.task_id,
                                    branch: fm.branch,
                                    summary,
                                    changed_files: fm.changed_files,
                                    verified: fm.verified,
                                    remaining,
                                    risks,
                                    durable: true,
                                    supersedes: None,
                                    created_at: Some(fm.created_at),
                                    allow_secret_like: true,
                                    allow_unknown_recipient: true,
                                },
                                Some(repo_root),
                            )?;
                            store.set_durable_ingest_hash(&rel_path, &hash)?;
                            store.append_event(
                                "system",
                                "durable.ingested",
                                None,
                                &serde_json::json!({ "path": rel_path, "kind": "handoff" }),
                            )?;
                            count += 1;
                        }
                    }
                }
                "proposal" => {
                    if let Ok(fm) = serde_yaml::from_str::<ProposalFrontmatter>(yaml_str) {
                        if !is_plain_record_id(&fm.id) {
                            continue;
                        }
                        let prop = Proposal {
                            id: fm.id,
                            key: fm.key,
                            title: fm.title,
                            body: body.trim().to_string(),
                            author: fm.author,
                            thread_id: fm.thread_id,
                            scope: fm.scope,
                            doc_refs: fm.doc_refs,
                            votes: fm.votes,
                            round: fm.round,
                            max_rounds: fm.max_rounds,
                            status: fm.status,
                            durable: true,
                            durable_path: None,
                            created_at: fm.created_at,
                            updated_at: fm.updated_at,
                        };
                        store.upsert_ingested_proposal(&prop)?;
                        store.set_durable_ingest_hash(&rel_path, &hash)?;
                        store.append_event(
                            "system",
                            "durable.ingested",
                            None,
                            &serde_json::json!({ "path": rel_path, "kind": "proposal" }),
                        )?;
                        count += 1;
                    }
                }
                _ => {}
            }
        }
    }

    Ok(count)
}

fn parse_handoff_sections(body: &str) -> (String, Vec<String>, Vec<String>) {
    let mut section = "summary";
    let mut summary_lines = Vec::new();
    let mut remaining = Vec::new();
    let mut risks = Vec::new();

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("### Summary") {
            section = "summary";
            continue;
        } else if trimmed.eq_ignore_ascii_case("### Remaining") {
            section = "remaining";
            continue;
        } else if trimmed.eq_ignore_ascii_case("### Risks") {
            section = "risks";
            continue;
        }

        match section {
            "summary" => {
                if !trimmed.is_empty() {
                    summary_lines.push(trimmed.to_string());
                }
            }
            "remaining" => {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    remaining.push(item.trim().to_string());
                }
            }
            "risks" => {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    risks.push(item.trim().to_string());
                }
            }
            _ => {}
        }
    }
    (summary_lines.join(" "), remaining, risks)
}

pub fn write_durable_fact(
    store: &Store,
    repo_root: &Path,
    fact: &Fact,
    config: &Config,
) -> Result<PathBuf, AppError> {
    guard_text("statement", &fact.statement, &config.security, false)?;
    let fm = DecisionFrontmatter {
        id: fact.id.clone(),
        key: fact.key.clone(),
        scope: fact.scope.clone(),
        doc_refs: fact.doc_refs.clone(),
        pinned: fact.pinned,
        author: fact.author.clone(),
        created_at: fact.created_at.clone(),
        supersedes: fact.supersedes_id.clone(),
        evidence: fact.evidence.clone(),
    };
    let yaml = serde_yaml::to_string(&fm)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("yaml serialize: {e}")))?;
    let content = format!("---\n{yaml}---\n{}\n", fact.statement);

    let slug = record_name(repo_root, "decisions", "key", &fact.key);
    let (rel_path, abs_path) = write_record_file(repo_root, "decisions", &slug, &content, config)?;
    store.set_durable_ingest_hash(&rel_path, &sha256_hex(content.as_bytes()))?;
    store.mark_durable("facts", &fact.id)?;
    Ok(abs_path)
}

pub fn write_durable_task(
    store: &Store,
    repo_root: &Path,
    task: &Task,
    config: &Config,
) -> Result<PathBuf, AppError> {
    guard_text("title", &task.title, &config.security, false)?;
    if let Some(ref acc) = task.acceptance {
        guard_text("acceptance", acc, &config.security, false)?;
    }
    let fm = TaskFrontmatter {
        id: task.id.clone(),
        kind: task.kind.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        owner: task.owner.clone(),
        scope: task.scope.clone(),
        repro_cmd: task.repro_cmd.clone(),
        depends_on: task.depends_on.clone(),
        doc_refs: task.doc_refs.clone(),
        url: task.url.clone(),
        head: task.head.clone(),
        base: task.base.clone(),
        ci: task.ci.clone(),
        review: task.review.clone(),
        reviewers: task.reviewers.clone(),
        writer: task.writer.clone(),
        observed_at: task.observed_at.clone(),
        owner_only: task.owner_only,
        updated_at: task.updated_at.clone(),
        updated_by: task.updated_by.clone(),
    };
    let yaml = serde_yaml::to_string(&fm)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("yaml serialize: {e}")))?;
    let body = match &task.acceptance {
        Some(acc) if !acc.trim().is_empty() => format!("Acceptance: {}\n", acc.trim()),
        _ => String::new(),
    };
    let content = format!("---\n{yaml}---\n{body}");

    let slug = record_name(repo_root, "tasks", "id", &task.id);
    let (rel_path, abs_path) = write_record_file(repo_root, "tasks", &slug, &content, config)?;
    store.set_durable_ingest_hash(&rel_path, &sha256_hex(content.as_bytes()))?;
    store.mark_durable("tasks", &task.id)?;
    Ok(abs_path)
}

pub fn write_durable_handoff(
    store: &Store,
    repo_root: &Path,
    handoff: &Handoff,
    config: &Config,
) -> Result<PathBuf, AppError> {
    guard_text("summary", &handoff.summary, &config.security, false)?;
    let fm = HandoffFrontmatter {
        id: handoff.id.clone(),
        from: handoff.from.clone(),
        to: handoff.to.clone(),
        task_id: handoff.task_id.clone(),
        branch: handoff.branch.clone(),
        status: handoff.status.clone(),
        created_at: handoff.created_at.clone(),
        changed_files: handoff.changed_files.clone(),
        verified: handoff.verified.clone(),
    };
    let yaml = serde_yaml::to_string(&fm)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("yaml serialize: {e}")))?;

    let mut body = format!("### Summary\n{}\n", handoff.summary);
    if !handoff.remaining.is_empty() {
        body.push_str("\n### Remaining\n");
        for item in &handoff.remaining {
            body.push_str(&format!("- {item}\n"));
        }
    }
    if !handoff.risks.is_empty() {
        body.push_str("\n### Risks\n");
        for item in &handoff.risks {
            body.push_str(&format!("- {item}\n"));
        }
    }
    let content = format!("---\n{yaml}---\n{body}");

    let (rel_path, abs_path) =
        write_record_file(repo_root, "handoffs", &handoff.id, &content, config)?;
    store.set_durable_ingest_hash(&rel_path, &sha256_hex(content.as_bytes()))?;
    store.mark_durable("handoffs", &handoff.id)?;
    Ok(abs_path)
}

pub fn write_durable_proposal(
    store: &Store,
    repo_root: &Path,
    proposal: &Proposal,
    config: &Config,
) -> Result<PathBuf, AppError> {
    guard_text("title", &proposal.title, &config.security, false)?;
    guard_text("body", &proposal.body, &config.security, false)?;
    let fm = ProposalFrontmatter {
        id: proposal.id.clone(),
        key: proposal.key.clone(),
        title: proposal.title.clone(),
        author: proposal.author.clone(),
        thread_id: proposal.thread_id.clone(),
        scope: proposal.scope.clone(),
        doc_refs: proposal.doc_refs.clone(),
        votes: proposal.votes.clone(),
        round: proposal.round,
        max_rounds: proposal.max_rounds,
        status: proposal.status.clone(),
        created_at: proposal.created_at.clone(),
        updated_at: proposal.updated_at.clone(),
    };
    let yaml = serde_yaml::to_string(&fm)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("yaml serialize: {e}")))?;
    let content = format!("---\n{yaml}---\n{}\n", proposal.body);

    let (rel_path, abs_path) =
        write_record_file(repo_root, "proposals", &proposal.id, &content, config)?;
    store.set_durable_ingest_hash(&rel_path, &sha256_hex(content.as_bytes()))?;
    store.mark_durable("proposals", &proposal.id)?;
    Ok(abs_path)
}

/// Promotes a live `fact`, `task`, `handoff`, or `proposal` record by ID to `<repo_root>/.parley/`.
pub fn promote_record(
    store: &Store,
    repo_root: &Path,
    id: &str,
    actor: &str,
    config: &Config,
) -> Result<PathBuf, AppError> {
    let path = if let Some(fact) = store.get_fact(id)? {
        write_durable_fact(store, repo_root, &fact, config)?
    } else if let Some(task) = store.get_task(id)? {
        write_durable_task(store, repo_root, &task, config)?
    } else if let Some(handoff) = store.get_handoff(id)? {
        write_durable_handoff(store, repo_root, &handoff, config)?
    } else if let Some(proposal) = store.get_proposal(id)? {
        write_durable_proposal(store, repo_root, &proposal, config)?
    } else {
        return Err(AppError::InvalidInput(format!(
            "record `{id}` not found in facts, tasks, handoffs, or proposals"
        )));
    };

    store.append_event(
        actor,
        "durable.promoted",
        Some(id),
        &serde_json::json!({ "path": path.to_string_lossy() }),
    )?;
    Ok(path)
}
