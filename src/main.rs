use clap::Parser;
use parley::cli::{execute, Cli, OutputFormat};
use parley::error::AppError;
use serde_json::json;
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let format = cli.format;
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("parley error: failed to determine current directory: {e}");
            return ExitCode::from(1);
        }
    };

    match execute(cli, &cwd) {
        Ok(out) => {
            if !out.is_empty() {
                print!("{out}");
            }
            ExitCode::SUCCESS
        }
        Err(AppError::ChildExit(code)) => ExitCode::from((code & 0xff) as u8),
        Err(err) => {
            let code = err.exit_code() as u8;
            if format == OutputFormat::Json {
                let payload = match &err {
                    AppError::StrictConflict { message, conflicts } => json!({
                        "error": message,
                        "exit_code": code,
                        "conflicts": conflicts
                    }),
                    _ => json!({
                        "error": err.to_string(),
                        "exit_code": code
                    }),
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| err.to_string())
                );
            } else {
                eprintln!("error: {err}");
                if let AppError::StrictConflict { conflicts, .. } = &err {
                    for c in conflicts {
                        eprintln!(
                            "  - held by `{}` ({}, {}): `{}`",
                            c.owner,
                            c.mode,
                            c.owner_status,
                            c.overlapping_globs.join(", ")
                        );
                    }
                }
            }
            ExitCode::from(code)
        }
    }
}
