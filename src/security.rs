use crate::config::SecurityConfig;
use crate::error::AppError;
use regex::Regex;
use std::cell::RefCell;
use std::sync::OnceLock;

thread_local! {
    /// What `secret_action = "warn"` found since [`take_warnings`] was called last.
    static WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The warnings of this thread's current call, for an answer that can't use stderr (MCP).
pub fn take_warnings() -> Vec<String> {
    WARNINGS.with_borrow_mut(std::mem::take)
}

static SECRET_PATTERNS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();

fn patterns() -> &'static Vec<(&'static str, Regex)> {
    SECRET_PATTERNS.get_or_init(|| {
        vec![
            (
                "AWS Access Key",
                Regex::new(r"\bAKIA[0-9A-Z]{16}\b").expect("valid regex"),
            ),
            (
                "GitHub Token",
                Regex::new(r"\b(?:gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,})\b")
                    .expect("valid regex"),
            ),
            (
                "API Secret Key",
                Regex::new(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{20,}\b").expect("valid regex"),
            ),
            (
                "Private Key Block",
                Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").expect("valid regex"),
            ),
            (
                "Bearer Token",
                Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{24,}").expect("valid regex"),
            ),
            (
                "URL Embedded Credentials",
                Regex::new(r"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^/\s:@]+:[^/\s@]+@[^\s/]+")
                    .expect("valid regex"),
            ),
        ]
    })
}

/// Scans text for secret patterns and applies `cfg.secret_action` (`reject`, `redact`, or `warn`).
pub fn guard_text(
    field: &str,
    value: &str,
    cfg: &SecurityConfig,
    allow_secret_like: bool,
) -> Result<String, AppError> {
    if !cfg.scan_secrets || allow_secret_like || value.is_empty() {
        return Ok(value.to_string());
    }

    let mut current = value.to_string();
    let action = cfg.secret_action.to_ascii_lowercase();

    for (kind, re) in patterns() {
        if re.is_match(&current) {
            match action.as_str() {
                "reject" => {
                    return Err(AppError::SecretRejected {
                        kind: (*kind).to_string(),
                        field: field.to_string(),
                    });
                }
                "redact" => {
                    current = re
                        .replace_all(&current, format!("[REDACTED:{kind}]"))
                        .into_owned();
                }
                "warn" => {
                    let warning = format!("possible {kind} detected in `{field}`");
                    eprintln!("parley warning: {warning}");
                    WARNINGS.with_borrow_mut(|w| {
                        if !w.contains(&warning) {
                            w.push(warning);
                        }
                    });
                }
                _ => {
                    return Err(AppError::SecretRejected {
                        kind: (*kind).to_string(),
                        field: field.to_string(),
                    });
                }
            }
        }
    }

    Ok(current)
}

/// Takes out what looks like a secret, whatever `cfg.secret_action` says. For text that parley
/// composes itself, where refusing would stop something the user didn't write.
pub fn redact_text(value: &str, cfg: &SecurityConfig) -> String {
    let mut out = value.to_string();
    if cfg.scan_secrets {
        for (kind, re) in patterns() {
            out = re
                .replace_all(&out, format!("[REDACTED:{kind}]"))
                .into_owned();
        }
    }
    out
}

/// Refuses a whole record before it is written to a file that is committed. There is no
/// override, and nothing is redacted, because the text has been stored already. What the file
/// contains `before` doesn't count, so that an old record can still change its status.
pub fn check_record(content: &str, before: &str, cfg: &SecurityConfig) -> Result<(), AppError> {
    if !cfg.scan_secrets || cfg.secret_action.eq_ignore_ascii_case("warn") {
        return Ok(());
    }
    for (kind, re) in patterns() {
        if re.find_iter(content).any(|m| !before.contains(m.as_str())) {
            return Err(AppError::SecretRejected {
                kind: (*kind).to_string(),
                field: "record".to_string(),
            });
        }
    }
    Ok(())
}

/// Guards every text of a list.
pub fn guard_list(
    field: &str,
    values: &[String],
    cfg: &SecurityConfig,
    allow_secret_like: bool,
) -> Result<Vec<String>, AppError> {
    values
        .iter()
        .map(|v| guard_text(field, v, cfg, allow_secret_like))
        .collect()
}

/// Convenience helper for optional string fields.
pub fn guard_opt_text(
    field: &str,
    value: Option<String>,
    cfg: &SecurityConfig,
    allow_secret_like: bool,
) -> Result<Option<String>, AppError> {
    match value {
        Some(v) => Ok(Some(guard_text(field, &v, cfg, allow_secret_like)?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rejects_aws_and_api_keys() {
        let cfg = SecurityConfig::default();
        let err =
            guard_text("statement", "token is AKIAIOSFODNN7EXAMPLE", &cfg, false).unwrap_err();
        assert_eq!(err.exit_code(), 4);

        let err2 = guard_text(
            "body",
            "key=sk-ant-api03-1234567890abcdef1234567890",
            &cfg,
            false,
        )
        .unwrap_err();
        assert_eq!(err2.exit_code(), 4);
    }

    #[test]
    fn test_redacts_when_configured() {
        let cfg = SecurityConfig {
            scan_secrets: true,
            secret_action: "redact".to_string(),
        };
        let out = guard_text(
            "body",
            "postgres://admin:supersecret@db.internal:5432/app",
            &cfg,
            false,
        )
        .unwrap();
        assert!(out.contains("[REDACTED:URL Embedded Credentials]"));
        assert!(!out.contains("supersecret"));
    }

    #[test]
    fn test_allows_normal_text_and_override() {
        let cfg = SecurityConfig::default();
        let safe = guard_text(
            "statement",
            "Tests run via cargo test --offline",
            &cfg,
            false,
        )
        .unwrap();
        assert_eq!(safe, "Tests run via cargo test --offline");

        let allowed = guard_text("statement", "AKIAIOSFODNN7EXAMPLE", &cfg, true).unwrap();
        assert_eq!(allowed, "AKIAIOSFODNN7EXAMPLE");
    }
}
