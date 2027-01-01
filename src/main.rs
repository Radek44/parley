use clap::{ArgMatches, CommandFactory, Parser};
use parley::cli::{execute, Cli, OutputFormat};
use parley::error::AppError;
use parley::hook::{refuse_unchecked_edit, HookInput};
use serde_json::json;
use std::process::ExitCode;

/// Whether the command line that failed to parse was a `parley hook …` call.
fn is_hook_call() -> bool {
    hook_call().is_some()
}

/// What can be read of a `parley hook …` command line that failed to parse.
fn hook_call() -> Option<ArgMatches> {
    let mut matches = Cli::command()
        .ignore_errors(true)
        .try_get_matches_from(std::env::args_os())
        .ok()?;
    matches
        .remove_subcommand()
        .filter(|(name, _)| name == "hook")
        .map(|(_, hook)| hook)
}

/// What the edit hook does when its command line has an option that this version doesn't have.
fn skip_edit_check(edit: &ArgMatches, err: clap::Error) -> Result<String, AppError> {
    let cwd = std::env::current_dir()?;
    // Options after the unknown one may be missing from `edit`.
    let block = edit.get_flag("block") || std::env::args_os().any(|arg| arg == "--block");
    let file = edit.get_one::<String>("file").map(String::as_str);
    let input = match file {
        Some(_) => HookInput::default(),
        None => HookInput::from_stdin(),
    };
    let err = AppError::InvalidInput(err.to_string());
    refuse_unchecked_edit(&cwd, None, file, block, &input, err)
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // Settings can name a hook that this version doesn't have. Exit code 2 would
        // block the agent's tool call, so say what is wrong and let it continue.
        Err(err) if err.use_stderr() && is_hook_call() => {
            let hook = hook_call();
            let Some(edit) = hook.as_ref().and_then(|h| h.subcommand_matches("pre-edit")) else {
                eprintln!("parley hook skipped: {err}");
                return ExitCode::SUCCESS;
            };
            // Strict mode refuses an edit that isn't checked.
            match skip_edit_check(edit, err) {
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
