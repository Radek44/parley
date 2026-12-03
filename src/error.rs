use crate::model::Conflict;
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

    #[error("secret rejected in `{field}`: detected {kind}")]
    SecretRejected { kind: String, field: String },

    #[error("internal error: {0}")]
    Internal(#[from] anyhow::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("command exited with code {0}")]
    ChildExit(i32),
}

impl AppError {
    /// Returns the CLI exit code defined in `docs/PROTOCOL.md`.
    pub fn exit_code(&self) -> i32 {
        match self {
            AppError::InvalidInput(_) => 2,
            AppError::StrictConflict { .. } => 3,
            AppError::SecretRejected { .. } => 4,
            AppError::ChildExit(code) => *code,
            AppError::Internal(_) | AppError::Io(_) | AppError::Db(_) => 1,
        }
    }
}
