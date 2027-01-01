//! parley's hook entries in Claude Code's settings files: the user's own
//! `~/.claude/settings.json` (`parley setup`) and a repository's `.claude/settings.json`
//! (`parley init --hooks`). Both get the same entries.

use crate::error::AppError;
use crate::util::atomic_write_through_links;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

struct Hook {
    event: &'static str,
    matcher: Option<&'static str>,
    /// The part after `parley hook`.
    name: &'static str,
}

const EDIT_TOOLS: &str = "Edit|Write|MultiEdit|NotebookEdit";
/// What earlier versions wrote for [`EDIT_TOOLS`].
const OLD_EDIT_TOOLS: &str = "Edit|Write|MultiEdit";

const HOOKS: [Hook; 6] = [
    Hook {
        event: "SessionStart",
        matcher: None,
        name: "session-start",
    },
    Hook {
        event: "PreToolUse",
        matcher: Some(EDIT_TOOLS),
        name: "pre-edit",
    },
    Hook {
        event: "PreToolUse",
        matcher: Some("Bash|mcp__.*"),
        name: "pre-tool",
    },
    Hook {
        event: "Stop",
        matcher: None,
        name: "stop",
    },
    Hook {
        event: "SessionEnd",
        matcher: None,
        name: "session-end",
    },
    Hook {
        event: "Notification",
        matcher: Some("permission_prompt|idle_prompt"),
        name: "notification",
    },
];

/// What Claude Code does with an edit when the hook that checks it can't start, crashes or
/// takes too long. Versions before 2.1.295 ignore the field and go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OnFailure {
    /// Refuse the edit
    Block,
    /// Let the edit through, as without the setting
    Continue,
}

const ON_FAILURE: &str = "onFailure";

/// What earlier versions of `parley init --hooks` wrote, and the hook that replaced it.
const OLD_COMMANDS: [(&str, &str); 2] = [
    (
        "parley brief --harness claude-code --format md --no-ack",
        "session-start",
    ),
    ("parley leave --harness claude-code", "session-end"),
];

fn is_old_command(item: &Value, name: &str) -> bool {
    OLD_COMMANDS
        .iter()
        .any(|(old, hook)| *hook == name && command_of(item) == Some(old))
}

/// Splits a hook command that runs parley into the program and its arguments.
fn parley_call(command: &str) -> Option<(&str, &str)> {
    if let Some(args) = command.strip_prefix("parley ") {
        return Some(("parley", args));
    }
    for name in ["parley", "parley.exe", "parley'", "parley\""] {
        let needle = format!("{name} hook ");
        for (at, _) in command.match_indices(&needle) {
            if command[..at].ends_with(['/', '\\']) {
                let end = at + name.len();
                return Some((&command[..end], &command[end + 1..]));
            }
        }
    }
    None
}

fn command_of(item: &Value) -> Option<&str> {
    item.get("command").and_then(Value::as_str)
}

fn is_hook(item: &Value, name: &str) -> bool {
    command_of(item)
        .and_then(parley_call)
        .is_some_and(|(_, args)| {
            let mut words = args.split_whitespace();
            words.next() == Some("hook") && words.next() == Some(name)
        })
}

fn items(entry: &Value) -> &[Value] {
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn items_mut(entry: &mut Value) -> Option<&mut Vec<Value>> {
    entry.get_mut("hooks").and_then(Value::as_array_mut)
}

/// Takes the matching commands out of the entries of one event. An entry that has nothing
/// else goes too; other commands in it stay.
fn remove_items(entries: &mut Vec<Value>, matches: impl Fn(&Value) -> bool) -> bool {
    let mut removed = false;
    entries.retain_mut(|entry| {
        let Some(list) = items_mut(entry) else {
            return true;
        };
        let before = list.len();
        list.retain(|item| !matches(item));
        removed |= list.len() != before;
        list.len() == before || !list.is_empty()
    });
    removed
}

fn read_settings(path: &Path) -> Result<Value, AppError> {
    if !path.is_file() {
        return Ok(json!({}));
    }
    let raw = std::fs::read_to_string(path)?;
    serde_json::from_str(&raw)
        .map_err(|e| AppError::InvalidInput(format!("failed to parse {}: {e}", path.display())))
}

fn write_settings(path: &Path, settings: &Value) -> Result<(), AppError> {
    let out = serde_json::to_string_pretty(settings)
        .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
    atomic_write_through_links(path, format!("{out}\n").as_bytes())?;
    Ok(())
}

/// A program path the way it has to stand in a shell command.
fn shell_word(program: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/\\._-+:@%".contains(c);
    if program.chars().all(plain) {
        program.to_string()
    } else {
        format!("'{}'", program.replace('\'', "'\\''"))
    }
}

/// Adds the hooks that are missing and brings older ones up to date. `program` is the binary
/// to run, or `None` for a file that others share: it gets the plain name `parley`, and
/// entries that name another program keep it. Options added to a command stay, and so does
/// what happens when the edit hook fails, unless `on_failure` says otherwise.
pub fn install(
    path: &Path,
    program: Option<&str>,
    on_failure: Option<OnFailure>,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), AppError> {
    let mut settings = read_settings(path)?;
    let before = settings.clone();
    let hooks = settings
        .as_object_mut()
        .ok_or_else(|| AppError::InvalidInput(format!("{} must be a JSON object", path.display())))?
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| AppError::InvalidInput("`hooks` must be an object".into()))?;

    let word = program.map(shell_word);
    for hook in &HOOKS {
        let entries = hooks
            .entry(hook.event)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| {
                AppError::InvalidInput(format!("`hooks.{}` must be an array", hook.event))
            })?;
        remove_items(entries, |item| is_old_command(item, hook.name));
        update_entry(entries, hook, word.as_deref());
        if let (Some(choice), "pre-edit") = (on_failure, hook.name) {
            set_on_failure(entries, hook.name, choice);
        }
    }

    if settings != before {
        if !dry_run {
            write_settings(path, &settings)?;
        }
        actions.push(format!("configure Claude Code hooks in {}", path.display()));
    }
    Ok(())
}

fn update_entry(entries: &mut Vec<Value>, hook: &Hook, program: Option<&str>) {
    let matcher_is_old = |entry: &Value| {
        hook.name == "pre-edit"
            && entry.get("matcher").and_then(Value::as_str) == Some(OLD_EDIT_TOOLS)
    };
    let mut found = false;
    let mut moved: Option<Value> = None;
    for entry in entries.iter_mut() {
        let old_matcher = matcher_is_old(entry);
        let Some(list) = items_mut(entry) else {
            continue;
        };
        let Some(at) = list.iter().position(|item| is_hook(item, hook.name)) else {
            continue;
        };
        found = true;
        let command = command_of(&list[at]).unwrap_or_default().to_string();
        if let (Some(program), Some((_, args))) = (program, parley_call(&command)) {
            list[at]["command"] = json!(format!("{program} {args}"));
        }
        if old_matcher {
            // Other commands in this entry keep the tools they were set up for.
            if list.len() == 1 {
                entry["matcher"] = json!(EDIT_TOOLS);
            } else {
                moved = Some(list.remove(at));
            }
        }
        break;
    }
    let item = match moved {
        Some(item) => item,
        None if found => return,
        None => json!({
            "type": "command",
            "command": format!(
                "{} hook {} --harness claude-code",
                program.unwrap_or("parley"),
                hook.name
            ),
        }),
    };
    let mut entry = Map::new();
    if let Some(m) = hook.matcher {
        entry.insert("matcher".to_string(), json!(m));
    }
    entry.insert("hooks".to_string(), json!([item]));
    entries.push(Value::Object(entry));
}

fn set_on_failure(entries: &mut [Value], name: &str, choice: OnFailure) {
    for item in entries.iter_mut().filter_map(items_mut).flatten() {
        if !is_hook(item, name) {
            continue;
        }
        let Some(item) = item.as_object_mut() else {
            continue;
        };
        match choice {
            OnFailure::Block => item.insert(ON_FAILURE.to_string(), json!("block")),
            OnFailure::Continue => item.remove(ON_FAILURE),
        };
    }
}

/// Whether Claude Code refuses an edit when parley's edit hook fails. `paths` are settings
/// files in the order in which Claude Code ranks them, the strongest last: of the same command
/// in several files it runs only the one from the strongest.
pub fn edit_hook_blocks_on_failure(paths: &[&Path]) -> bool {
    let mut by_command: BTreeMap<String, bool> = BTreeMap::new();
    for settings in paths.iter().filter_map(|p| read_settings(p).ok()) {
        let entries = settings.pointer("/hooks/PreToolUse");
        for item in entries
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(items)
            .filter(|item| is_hook(item, "pre-edit"))
        {
            let blocks = item.get(ON_FAILURE).and_then(Value::as_str) == Some("block");
            by_command.insert(command_of(item).unwrap_or_default().to_string(), blocks);
        }
    }
    by_command.into_values().any(|blocks| blocks)
}

/// Takes parley's commands out of a settings file and leaves everything else.
pub fn uninstall(path: &Path, dry_run: bool, actions: &mut Vec<String>) -> Result<(), AppError> {
    let raw = std::fs::read_to_string(path)?;
    let Ok(mut settings) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let mut changed = false;
    for entries in hooks.values_mut().filter_map(Value::as_array_mut) {
        changed |= remove_items(entries, |item| {
            command_of(item).and_then(parley_call).is_some()
        });
    }
    if changed {
        if !dry_run {
            write_settings(path, &settings)?;
        }
        actions.push(format!("remove Claude Code hooks from {}", path.display()));
    }
    Ok(())
}

/// How complete parley's hooks are in one settings file, or in several that count together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookStatus {
    /// `configured`, `outdated` (all there, but one from an earlier version), `partial` or
    /// `missing`.
    pub status: &'static str,
    /// Events that lack a hook.
    pub missing: Vec<String>,
}

pub fn inspect(paths: &[&Path]) -> HookStatus {
    let files: Vec<Value> = paths.iter().filter_map(|p| read_settings(p).ok()).collect();
    let mut missing: Vec<String> = Vec::new();
    let mut present = 0usize;
    let mut outdated = false;
    for hook in &HOOKS {
        let found: Vec<&Value> = files
            .iter()
            .filter_map(|s| s.pointer(&format!("/hooks/{}", hook.event))?.as_array())
            .flatten()
            .filter(|entry| {
                items(entry)
                    .iter()
                    .any(|i| is_hook(i, hook.name) || is_old_command(i, hook.name))
            })
            .collect();
        if found.is_empty() {
            if !missing.iter().any(|m| m == hook.event) {
                missing.push(hook.event.to_string());
            }
            continue;
        }
        present += 1;
        outdated |= hook.name == "pre-edit"
            && found
                .iter()
                .all(|e| e.get("matcher").and_then(Value::as_str) == Some(OLD_EDIT_TOOLS));
    }
    let status = match (present, missing.is_empty()) {
        (0, _) => "missing",
        (_, false) => "partial",
        _ if outdated => "outdated",
        _ => "configured",
    };
    HookStatus { status, missing }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &tempfile::TempDir, settings: Value) -> std::path::PathBuf {
        let path = dir.path().join("settings.json");
        std::fs::write(&path, settings.to_string()).unwrap();
        path
    }

    fn commands(path: &Path, event: &str) -> Vec<(String, String)> {
        let settings = read_settings(path).unwrap();
        let mut out = Vec::new();
        for entry in settings["hooks"][event].as_array().unwrap() {
            for item in items(entry) {
                out.push((
                    entry["matcher"].as_str().unwrap_or("").to_string(),
                    command_of(item).unwrap().to_string(),
                ));
            }
        }
        out
    }

    #[test]
    fn test_older_entries_are_updated_and_keep_their_options() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            &dir,
            json!({ "hooks": {
                "SessionStart": [{ "hooks": [
                    { "type": "command", "command": OLD_COMMANDS[0].0 },
                    { "type": "command", "command": "echo mine" }
                ]}],
                "SessionEnd": [{ "hooks": [{ "type": "command", "command": OLD_COMMANDS[1].0 }] }],
                "PreToolUse": [{ "matcher": OLD_EDIT_TOOLS, "hooks": [
                    { "type": "command", "command": "/old/bin/parley hook pre-edit --harness claude-code --block" },
                    { "type": "command", "command": "lint" }
                ]}]
            }}),
        );
        assert_eq!(inspect(&[&path]).status, "partial");
        let mut actions = Vec::new();
        install(&path, Some("/new dir/parley"), None, false, &mut actions).unwrap();
        assert_eq!(inspect(&[&path]).status, "configured");
        assert_eq!(
            commands(&path, "SessionStart"),
            [
                (String::new(), "echo mine".to_string()),
                (
                    String::new(),
                    "'/new dir/parley' hook session-start --harness claude-code".to_string()
                ),
            ]
        );
        let edits = commands(&path, "PreToolUse");
        assert_eq!(edits.len(), 3, "{edits:?}");
        assert_eq!(edits[0], (OLD_EDIT_TOOLS.to_string(), "lint".to_string()));
        assert_eq!(edits[1].0, EDIT_TOOLS);
        assert_eq!(
            edits[1].1,
            "'/new dir/parley' hook pre-edit --harness claude-code --block"
        );
        assert_eq!(commands(&path, "SessionEnd").len(), 1);

        // Nothing to do the second time.
        actions.clear();
        install(&path, Some("/new dir/parley"), None, false, &mut actions).unwrap();
        assert!(actions.is_empty(), "{actions:?}");

        uninstall(&path, false, &mut actions).unwrap();
        assert_eq!(inspect(&[&path]).status, "missing");
        assert_eq!(commands(&path, "PreToolUse").len(), 1);
        assert_eq!(commands(&path, "SessionStart").len(), 1);
    }

    #[test]
    fn test_a_shared_file_gets_the_plain_name_and_a_custom_matcher_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            &dir,
            json!({ "hooks": { "PreToolUse": [{ "matcher": "Write", "hooks": [
                { "type": "command", "command": "tools/parley hook pre-edit" }
            ]}]}}),
        );
        install(&path, None, None, false, &mut Vec::new()).unwrap();
        let edits = commands(&path, "PreToolUse");
        assert_eq!(
            edits[0],
            (
                "Write".to_string(),
                "tools/parley hook pre-edit".to_string()
            )
        );
        assert_eq!(edits[1].1, "parley hook pre-tool --harness claude-code");
        assert_eq!(inspect(&[&path]).status, "configured");
    }

    #[test]
    fn test_blocking_on_failure_is_a_choice_that_stays() {
        let edit_hook = |path: &Path| {
            let settings = read_settings(path).unwrap();
            let entries = settings["hooks"]["PreToolUse"].as_array().unwrap();
            let all = entries.iter().flat_map(items);
            let (edit, rest): (Vec<Value>, Vec<Value>) =
                all.cloned().partition(|item| is_hook(item, "pre-edit"));
            assert!(rest.iter().all(|item| item.get(ON_FAILURE).is_none()));
            assert_eq!(edit.len(), 1);
            edit[0].get(ON_FAILURE).cloned()
        };
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, json!({}));
        let set = |choice| {
            let mut actions = Vec::new();
            install(&path, None, choice, false, &mut actions).unwrap();
            actions.len()
        };
        assert_eq!(set(None), 1);
        assert_eq!(edit_hook(&path), None, "nothing blocks unless asked for");
        assert!(!edit_hook_blocks_on_failure(&[&path]));

        assert_eq!(set(Some(OnFailure::Block)), 1);
        assert_eq!(edit_hook(&path), Some(json!("block")));
        assert!(edit_hook_blocks_on_failure(&[&path]));
        assert_eq!(set(None), 0, "an update keeps the choice");

        // The same command in a stronger file replaces this one, another command doesn't.
        let other = tempfile::tempdir().unwrap();
        let other = write(&other, json!({}));
        install(&other, None, None, false, &mut Vec::new()).unwrap();
        assert!(!edit_hook_blocks_on_failure(&[&path, &other]));
        assert!(edit_hook_blocks_on_failure(&[&other, &path]));
        install(&other, Some("/b/parley"), None, false, &mut Vec::new()).unwrap();
        assert!(edit_hook_blocks_on_failure(&[&path, &other]));

        assert_eq!(set(Some(OnFailure::Continue)), 1);
        assert_eq!(edit_hook(&path), None);

        set(Some(OnFailure::Block));
        uninstall(&path, false, &mut Vec::new()).unwrap();
        let left = std::fs::read_to_string(&path).unwrap();
        assert!(
            !left.contains("parley") && !left.contains(ON_FAILURE),
            "{left}"
        );
    }

    #[test]
    fn test_only_commands_that_run_parley_count() {
        for (command, program) in [
            ("parley hook stop", Some("parley")),
            ("/a b/parley hook stop", Some("/a b/parley")),
            ("'/a b/parley' hook stop", Some("'/a b/parley'")),
            ("C:\\bin\\parley.exe hook stop", Some("C:\\bin\\parley.exe")),
            ("/a/notparley hook stop", None),
            ("echo parley", None),
        ] {
            assert_eq!(parley_call(command).map(|(p, _)| p), program, "{command}");
        }
    }
}
