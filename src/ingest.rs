use crate::error::AppError;
use crate::store::MessageSendRequest;
use crate::util::new_ulid;
use crate::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct IngestOptions {
    pub dir: PathBuf,
    pub to: Option<Vec<String>>,
    pub kind: Option<String>,
    pub sender: Option<String>,
    pub thread_id: Option<String>,
    pub max_bytes: usize,
    pub watch: bool,
    pub interval_ms: u64,
    pub allow_secret_like: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestEntry {
    pub path: String,
    pub filename: String,
    pub sender: String,
    pub to: Vec<String>,
    pub kind: String,
    pub seq: i64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestReport {
    pub dir: String,
    pub scanned: usize,
    pub ingested: usize,
    pub skipped_unchanged: usize,
    pub entries: Vec<IngestEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(s) => s
                .split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect(),
            Self::Many(v) => v
                .into_iter()
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct IngestFrontmatter {
    from: Option<String>,
    author: Option<String>,
    agent: Option<String>,
    to: Option<StringOrVec>,
    kind: Option<String>,
    thread: Option<String>,
    thread_id: Option<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn split_yaml_frontmatter(raw: &str) -> (IngestFrontmatter, &str) {
    let rest = if let Some(r) = raw.strip_prefix("---\n") {
        r
    } else if let Some(r) = raw.strip_prefix("---\r\n") {
        r
    } else {
        return (IngestFrontmatter::default(), raw);
    };
    let end = rest
        .find("\n---\n")
        .map(|i| (i, i + 5))
        .or_else(|| rest.find("\r\n---\r\n").map(|i| (i, i + 7)));
    let Some((yaml_end, body_start)) = end else {
        return (IngestFrontmatter::default(), raw);
    };
    match serde_yaml::from_str::<IngestFrontmatter>(&rest[..yaml_end]) {
        Ok(fm) => (fm, &rest[body_start..]),
        Err(_) => (IngestFrontmatter::default(), raw),
    }
}

fn sender_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let (prefix, _) = stem.split_once(['-', '_'])?;
    let trimmed = prefix.trim();
    if trimmed.is_empty()
        || trimmed.chars().all(|c| c.is_ascii_digit())
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize, filename: &str) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n\n[truncated at {end} bytes; see `{filename}`]",
        &trimmed[..end]
    )
}

fn is_supported_ingest_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name.starts_with('.') {
        return false;
    }
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("md" | "txt" | "json" | "log")
    )
}

pub fn ingest_once(
    engine: &Engine,
    agent_override: Option<&str>,
    harness_override: Option<&str>,
    opts: &IngestOptions,
) -> Result<IngestReport, AppError> {
    if !opts.dir.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "ingest directory does not exist: `{}`",
            opts.dir.display()
        )));
    }
    let (caller_agent, norm_h) = engine.identity(agent_override, harness_override)?;
    engine.touch_session(&caller_agent, &norm_h)?;

    let mut files: Vec<PathBuf> = std::fs::read_dir(&opts.dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file() && is_supported_ingest_file(p))
        .collect();
    files.sort();

    let mut entries = Vec::new();
    let mut skipped_unchanged = 0usize;
    let max_bytes = opts.max_bytes.max(128);

    for path in files {
        let bytes = std::fs::read(&path)?;
        let hash = sha256_hex(&bytes);
        let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let path_key = canon.to_string_lossy().into_owned();

        if engine.store.get_ingested_file_hash(&path_key)?.as_deref() == Some(hash.as_str()) {
            skipped_unchanged += 1;
            continue;
        }

        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("note.md")
            .to_string();
        let raw = String::from_utf8_lossy(&bytes);
        let (fm, body) = split_yaml_frontmatter(&raw);

        let sender = opts
            .sender
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                fm.from
                    .or(fm.author)
                    .or(fm.agent)
                    .map(|s| s.trim().trim_start_matches('@').to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| sender_from_filename(&path))
            .unwrap_or_else(|| caller_agent.clone());

        let to = opts
            .to
            .clone()
            .filter(|v| !v.is_empty())
            .or_else(|| fm.to.map(StringOrVec::into_vec).filter(|v| !v.is_empty()))
            .unwrap_or_else(|| vec!["#all".to_string()]);

        let kind = opts
            .kind
            .clone()
            .or(fm.kind)
            .unwrap_or_else(|| "info".to_string());

        let thread_id = opts
            .thread_id
            .clone()
            .or(fm.thread)
            .or(fm.thread_id)
            .filter(|s| !s.trim().is_empty());

        let clean_body = truncate_utf8_bytes(body, max_bytes, &filename);
        let final_body = if clean_body.is_empty() {
            format!("[ingest: {filename}] (empty file)")
        } else {
            format!("[ingest: {filename}]\n{clean_body}")
        };

        let ref_str = path.to_string_lossy().into_owned();
        let msg = engine.store.send_message(MessageSendRequest {
            from: sender.clone(),
            to: to.clone(),
            kind: kind.clone(),
            body: final_body,
            refs: vec![ref_str],
            thread_id,
            reply_to: None,
            corrects: Vec::new(),
            retracts: Vec::new(),
            allow_secret_like: opts.allow_secret_like,
            allow_unknown_recipient: true,
        })?;

        engine
            .store
            .record_ingested_file(&path_key, &hash, msg.seq)?;
        engine.store.append_event(
            &sender,
            "ingest.file_posted",
            Some(&new_ulid()),
            &serde_json::json!({
                "path": path_key,
                "filename": filename,
                "seq": msg.seq,
                "sha256": hash,
            }),
        )?;

        entries.push(IngestEntry {
            path: path_key,
            filename,
            sender,
            to,
            kind,
            seq: msg.seq,
            sha256: hash,
        });
    }

    let scanned = skipped_unchanged + entries.len();
    let ingested = entries.len();
    engine.touch_registry();
    Ok(IngestReport {
        dir: opts.dir.to_string_lossy().into_owned(),
        scanned,
        ingested,
        skipped_unchanged,
        entries,
    })
}

pub fn run_ingest_watch(
    engine: &Engine,
    agent_override: Option<&str>,
    harness_override: Option<&str>,
    opts: &IngestOptions,
) -> Result<(), AppError> {
    let sleep_dur = std::time::Duration::from_millis(opts.interval_ms.max(100));
    loop {
        let report = ingest_once(engine, agent_override, harness_override, opts)?;
        for entry in &report.entries {
            println!(
                "Ingested `{}` as `{}` -> {} [#{} {}]",
                entry.filename,
                entry.sender,
                entry.to.join(", "),
                entry.seq,
                entry.kind
            );
        }
        std::thread::sleep(sleep_dur);
    }
}
