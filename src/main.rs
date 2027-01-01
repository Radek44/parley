use clap::{CommandFactory, Parser};
use parley::cli::{execute, Cli, OutputFormat};
use parley::error::AppError;
use parley::hook::{refuse_unchecked_edit, HookInput};
use serde_json::json;
use std::process::ExitCode;

/// Whether the command line that failed to parse was a `parley hook …` call.
fn is_hook_call() -> bool {
    hook_call().is_some()
}

/// The hook that a command line names which failed to parse; empty if it isn't known.
fn hook_call() -> Option<String> {
    let matches = Cli::command()
        .ignore_errors(true)
        .try_get_matches_from(std::env::args_os())
        .ok()?;
    let hook = matches.subcommand_matches("hook")?;
    Some(hook.subcommand_name().unwrap_or_default().to_string())
}

/// What the edit hook does when its command line has an option that this version doesn't have.
fn skip_edit_check(err: clap::Error) -> Result<String, AppError> {
    let cwd = std::env::current_dir()?;
    let input = HookInput::from_stdin();
    let err = AppError::InvalidInput(err.to_string());
    refuse_unchecked_edit(&cwd, None, None, false, &input, err)
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // Settings can name a hook that this version doesn't have. Exit code 2 would
        // block the agent's tool call, so say what is wrong and let it continue.
        Err(err) if err.use_stderr() && is_hook_call() => {
            if hook_call().as_deref() != Some("pre-edit") {
                eprintln!("parley hook skipped: {err}");
                return ExitCode::SUCCESS;
            }
            // Strict mode refuses an edit that isn't checked.
            match skip_edit_check(err) {
                Ok(reply) => print!("{reply}"),
                Err(err @ AppError::EditNotChecked(_)) => {
                    eprintln!("error: {err}");
                    return ExitCode::from(err.exit_code() as u8);
                }
                Err(err) => eprintln!("parley hook skipped: {err}"),
            }
            return ExitCode::SUCCESS;
        }
        Err(err) => err.exit(),
    };
    let format = cli.format;
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) if is_hook_call() => {
            eprintln!("parley hook skipped: failed to determine current directory: {e}");
            return ExitCode::SUCCESS;
        }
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
        Err(err @ AppError::Queued(_)) => {
            if let AppError::Queued(out) = &err {
                print!("{out}");
            }
            ExitCode::from(err.exit_code() as u8)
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
