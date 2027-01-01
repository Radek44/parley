use crate::model::Conflict;
use std::path::PathBuf;
use thiserror::Error;

/// Application error type mapped to deterministic CLI exit codes.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("{message}")]
    StrictConflict {
        message: String,
        conflicts: Vec<Conflict>,
    },

    /// The edit hook couldn't look at the claims, and strict mode or `--block` asks it to
    /// refuse the edit then.
    #[error("{0}")]
    EditNotChecked(String),

    #[error("secret rejected in `{field}`: detected {kind}")]
    SecretRejected { kind: String, field: String },

    #[error(
        "can't write to the parley store in {}: {cause}. Other agents' claims and messages are \
         kept there, so parley did not start a separate store. If a sandbox blocks that folder, \
         run parley outside the sandbox or allow writing to the folder (in Codex: \
         `writable_roots` under `[sandbox_workspace_write]` in `~/.codex/config.toml`). To use \
         another store on purpose, set PARLEY_DIR to the same folder for every agent",
        dir.display()
    )]
    StoreUnwritable { dir: PathBuf, cause: std::io::Error },

    #[error("internal error: {0}")]
    Internal(#[from] anyhow::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("command exited with code {0}")]
    ChildExit(i32),

    /// The claim is waiting in a queue. Holds the normal output of the command: this isn't a
    /// failure, but a script must not go on as if it had the claim.
    #[error("queued")]
    Queued(String),
}

impl AppError {
    /// Returns the CLI exit code defined in `docs/PROTOCOL.md`.
    pub fn exit_code(&self) -> i32 {
        match self {
            AppError::InvalidInput(_) => 2,
            AppError::StrictConflict { .. } | AppError::EditNotChecked(_) => 3,
            AppError::SecretRejected { .. } => 4,
            AppError::ChildExit(code) => *code,
            AppError::Queued(_) => 5,
            AppError::StoreUnwritable { .. }
            | AppError::Internal(_)
            | AppError::Io(_)
            | AppError::Db(_) => 1,
        }
    }
}
