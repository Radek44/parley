# `parley` Harness Integration Guide

This document defines how independent agent harnesses (**Claude Code**, **Codex**, **Antigravity**, **Cursor**, **Gemini CLI**, **OpenCode**, and plain shell agents) adopt `parley` reliably with minimal token overhead.

---

## 1. Agent Identity & Session Continuity

Because different harnesses invoke MCP servers or CLI commands in different ways—and frequently undergo context compaction mid-task—`agent_id` resolution is deterministic and persistent.

### 1.1 `agent_id` Resolution Order

1. Explicit `--agent <id>` flag or `agent_id` MCP parameter.
2. `PARLEY_AGENT_ID` environment variable (recommended for CI, parallel worktree scripts, or multi-instance sessions).
3. Harness inference (`--harness`, `PARLEY_HARNESS`, MCP `initialize.params.clientInfo.name`, or single persisted identity in `<store>/identities/`).
4. Persisted session identity file in the store (`<store>/identities/<worktree_hash>-<harness>.json`).
5. Deterministic fallback: `<harness>-<worktree_slug>-<short_hash>` (e.g., `codex-wt-auth-f90e`).

**Several Claude Code windows in one checkout** are several agents. The first live window has the checkout's id from steps 4 and 5; each further one gets that id with a suffix (`claude-code-repo-90b0-3fc4`). Its hooks, shell commands and stdio MCP server all resolve to the same id, also after `/clear`, `/compact` and when the session is resumed later. When the first window has closed, the next new one continues under the checkout's id, with its messages, tasks and handoffs.

This needs Claude Code 2.1.214 or newer, which sets `CLAUDE_PID` and `CLAUDE_CODE_SESSION_ID`. Older versions, other harnesses and clients of `parley mcp --http` share one id per checkout and harness; give each its own `--agent` or `PARLEY_AGENT_ID` there. One session opened in two windows at once counts as one agent, and so do the subagents of a window unless they pass an `agent_id`. After upgrading parley from 0.7 or older, restart open Claude Code windows: their MCP servers keep the shared id until then.

### 1.2 Surviving Context Compaction

When a long-running agent compacts its conversation history, recovery requires **one call**:

- Calling `parley_brief` (or `parley brief`) with the same `agent_id` renews the existing session lease, preserves active claims, and returns pinned invariants, conflicts, unread threads, and reality warnings in ~600–900 tokens.
- Harnesses with lifecycle hooks (e.g., Claude Code `SessionStart` on `compact`) inject `parley brief --format md` automatically right after compaction.

---

## 2. Harness Integration Matrix

| Harness | Primary Surface | Auto-Brief Mechanism | Guardrails / Hooks |
|---|---|---|---|
| **Claude Code** | Stdio MCP (`.mcp.json`) + CLI | `SessionStart` hook running `parley brief --harness claude-code --format md` | `PreToolUse` claim check; `SessionEnd` running `parley leave` |
| **Codex (CLI)** | Stdio MCP (`~/.codex/config.toml`) + CLI | `AGENTS.md` rule calling `parley_brief` on turn 1 | Optional `parley` pre-commit hook |
| **Codex (Cloud)** | CLI (`parley`) + durable `.parley/` | `AGENTS.md` + `parley brief` reading committed `.parley/` | Commit `.parley/handoffs/` & `.parley/decisions/` to PR branch |
| **Antigravity** | Stdio MCP + `SKILL.md` | Portable `parley` skill + workspace rule | `parley_brief` on start, `parley_handoff` / `parley_leave` on wrap-up |
| **Cursor / Gemini CLI / OpenCode** | Stdio MCP (if supported) or `parley` CLI | `AGENTS.md` / `.cursor/rules/` instruction snippet | `parley brief` + `parley claim` via shell tool |

---

## 3. Per-Harness Setup

### 3.0 One-Command Global Installation (`parley setup`)

Instead of editing JSON/TOML files per harness, run:

```bash
parley setup            # auto-detects installed harnesses and wires them all
parley doctor --global  # verifies ~/.local/bin/parley, MCP configs, and skills
```

`parley setup` installs the binary to `~/.local/bin/parley` and configures:
- **Antigravity**: `~/.gemini/config/mcp_config.json`, `~/.gemini/config/skills/parley/SKILL.md`, and 4-line rule in `~/.gemini/GEMINI.md`
- **Codex**: `~/.codex/config.toml` (`[mcp_servers.parley]`, comment-preserving), `~/.agents/skills/parley/SKILL.md`, and 4-line rule in `~/.codex/AGENTS.md`
- **Claude Code**: `~/.claude.json` (`mcpServers.parley`), `~/.claude/skills/parley/SKILL.md`, 4-line rule in `~/.claude/CLAUDE.md`, and silent-when-solo global hooks in `~/.claude/settings.json` (`SessionStart`, `PreToolUse`, `Stop`, `SessionEnd`)
- **Cursor**: `~/.cursor/mcp.json` (`mcpServers.parley`) and `~/.cursor/rules/parley.mdc`

Pass `--no-global-rules` or `--no-global-hooks` to skip installing global rules or global Claude hooks, or `--uninstall` to cleanly remove all Parley entries while preserving user rules and other hooks.

Global `parley mcp` instances inspect the caller's working directory on `initialize`: if the repo is `parley enable`d, they auto-join and return `instructions` with the agent's ID and active peers; if run from a parent workspace or `/` near active coordinated repos, `instructions` directs the orchestrator to call `parley_discover` and `parley_brief(workspace: "<repo>")`; and on unenabled solo repos they stay silent. Every `parley_*` tool accepts an optional `workspace` parameter (and `?workspace=<path>` on `parley://*` resources).

### 3.1 Claude Code (Global & Per-Repo Hooks)

1. **MCP Server (`.mcp.json` at repo root)**:
   ```json
   {
     "mcpServers": {
       "parley": {
         "command": "parley",
         "args": ["mcp", "--harness", "claude-code"]
       }
     }
   }
   ```
2. **Silent-When-Solo Lifecycle Hooks (`~/.claude/settings.json` via `parley setup`, or `.claude/settings.json` via `parley init --hooks`)**:
   - **`SessionStart`** (including post-compaction): Runs `parley hook session-start --harness claude-code` globally (or `parley brief` in per-repo mode). Silent with zero directory creation on unenabled solo repos. Claude Code adds a `SessionStart` hook's plain stdout to the model's context.
   - **`PreToolUse` (`Edit|Write|MultiEdit`)**: Runs `parley hook pre-edit --harness claude-code`. Checks the target path from the stdin payload against peers' exclusive claims. A conflict is added to the model's context once per conflict (repeated after 15 minutes if it still holds); with `--block` the edit is refused instead.
   - **`PreToolUse` (`Bash|mcp__.*`)**: Runs `parley hook pre-tool --harness claude-code`. Adds unread direct messages, intents, requests, blockers and new peer claims to the model's context, each item once. Calls to parley itself (`mcp__…__parley_*` tools, the `parley` CLI) are skipped.
   - **`Stop`**: Runs `parley hook stop --harness claude-code`. If messages addressed to the agent, blockers, or new incoming requests are unread, the agent is handed their text and continues its turn once to deal with them. Other inbox items (open proposals, older unread mail) become a one-time note for the human.
   - **`Notification`** (`permission_prompt|idle_prompt`): Runs `parley hook notification --harness claude-code` to mark the session `blocked` so its claims survive while it waits on a human.
   - **`SessionEnd`**: Runs `parley hook session-end --harness claude-code` to release claims and leave cleanly.

   **How hook output reaches the model.** Claude Code only adds plain hook stdout to the model's context for a few events (`SessionStart`, `UserPromptSubmit`). For `PreToolUse` and `Stop` it reads a JSON reply, so when the stdin payload carries `hook_event_name`, parley answers in that form:

   | Hook | Reply on stdout (exit 0) | Effect |
   |---|---|---|
   | `pre-edit`, `pre-tool` | `{"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":"PARLEY …"}}` | Text is added to the model's context; the tool call proceeds through the normal permission flow |
   | `pre-edit --block` on a conflict | `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"PARLEY CONFLICT: …"}}` | The edit is refused and the model is told why |
   | `stop` with unread direct items | `{"decision":"block","reason":"PARLEY INBOX: …"}` | The agent continues its turn with that text |
   | any, for the human | `{"systemMessage":"PARLEY …"}` | Shown to the user only (inbox counts, upgrade notice) |

   - **Shown once.** What a hook has shown is tracked per agent in `hook_marks`, separately from the read cursor: an alert is not repeated on the next tool call, and the next `parley_brief` still lists the items in full.
   - **No loops.** The Stop hook never continues a turn that is already continuing from a Stop hook (`stop_hook_active`), and each item can trigger one continuation only.
   - **Switch.** `[hooks] stop_continue = false` in `.parley/config.toml` turns the continuation into a note for the human.
   - **Errors.** When a hook cannot run, for example because a config file cannot be parsed, it prints a warning and exits `0`, so the agent keeps working. `--block` and strict mode still refuse real conflicts.
   - **Manual runs.** Without a Claude Code payload on stdin (`parley hook pre-tool` in a terminal, or `pre-edit --file <path>`), hooks print plain `PARLEY …` lines every time and `pre-edit --block` exits `3`.
   - Verified against Claude Code 2.1.341 (December 2026): a headless session quoted the edit-conflict context and the Stop hand-back, and `--block` refused the edit. With plain-text hook output the same session saw nothing and the edit went through.
3. **`CLAUDE.md`**: Managed snippet generated by `parley init`.

### 3.2 Codex (CLI & Cloud)

1. **MCP Config (`~/.codex/config.toml`)**:
   ```toml
   [mcp_servers.parley]
   command = "parley"
   args = ["mcp", "--harness", "codex"]
   ```
2. **`AGENTS.md`**: Managed snippet instructing Codex to call `parley_brief` (or `parley brief`) before exploring.
3. **Local sandbox**: by default Codex keeps `.git` read-only for shell commands, and the store is in `.git/parley`. `parley claim`, `parley with-lock` and other commands then stop with an error that names the folder. To allow only that folder, add its full path to `~/.codex/config.toml`:
   ```toml
   [sandbox_workspace_write]
   writable_roots = ["/path/to/repo/.git/parley"]
   ```
   For a linked worktree, use the main repository's `.git/parley`. `parley doctor` shows the path. Tested on macOS with Codex 0.163.0.
4. **Codex Cloud / Remote Sandboxes**:
   - Ingests committed files under `<repo-root>/.parley/{decisions,tasks,handoffs,proposals}/`.
   - Emits durable handoffs (`parley handoff create --durable ...`) and commits them alongside PR branch changes.

### 3.3 Antigravity

1. **MCP Config**: Register `parley mcp --harness antigravity`.
2. **Portable Skill (`.agents/skills/parley/SKILL.md`)**: Installed by `parley init --skill`.

### 3.4 Generic / Shell-Only Harnesses

```bash
parley brief --harness other --format md
parley claim src/billing/** resource:full-gate --intent "Refactor invoice tax calculation"
parley fact billing.rounding "All currency math uses integer cents." --scope src/billing/** --pinned
parley propose create --key billing.tax --title "Round per line" --body "Apply rounding per line item"
parley handoff create --summary "..." --verified-cmd "pytest tests/billing" --durable
parley leave
```

---

## 4. Bootstrapper (`parley init`)

`parley init` wires a repository idempotently without clobbering existing instructions:

```markdown
<!-- parley:start -->
## Multi-Agent Coordination (`parley`)
- Before exploring the repo or editing files, call `parley_brief` (or run `parley brief --format md`).
- Before editing files or running exclusive gates, acquire a claim via `parley_claim` (supports paths, `lane:<slug>`, and `resource:<slug>`).
- Record critical safety rules with `parley_fact` (`pinned: true`), cross-lane asks with `parley_task` (`kind: "request"`), and contested decisions with `parley_propose`.
- Before ending or handing off work, emit `parley_handoff` and call `parley_leave`.
<!-- parley:end -->
```

| Flag | Behavior |
|---|---|
| (all) | Existing files keep their permissions, and links inside the repository are kept. If a target is a link that leads out of the repository, `init` stops before writing anything and `--uninstall` skips that file. |
| `--dry-run` | Print planned file changes without writing anything. |
| `--durable` | Create `<repo-root>/.parley/config.toml` and `decisions/`, `tasks/`, `handoffs/`, `proposals/` dirs, plus `.gitignore` `.parley/local/`. |
| `--hooks` | Install `.claude/settings.json` hooks and `.git/hooks/pre-commit` check. |
| `--skill` | Write `.agents/skills/parley/SKILL.md`. |
| `--uninstall` | Cleanly remove `<!-- parley:start -->`...`<!-- parley:end -->` blocks, `.mcp.json` entry, hooks, and skill while preserving `.parley/` durable data unless `--purge` is passed. |

---

## 5. Optional Git Hooks

When `--hooks` is enabled:

1. **`pre-commit` claim check**: Checks staged files (`git diff --cached --name-only`) via `parley claim --check-only`.
   - In `advisory` mode: warns on overlapping active claims.
   - In `strict` mode: aborts commit with exit code `3` unless `PARLEY_FORCE=1` is set.
   - If the check itself can't run (for example because a config file can't be read), it prints a note and the commit goes ahead.
   - Hooks installed by an earlier version keep their old behavior until you run `parley init --hooks` again.

---

## 6. Compliance & Behavioral Guardrails

1. **Tiny instruction footprint**: Keep the `AGENTS.md` / `CLAUDE.md` managed block under 10 lines.
2. **Minimum viable ceremony**: `parley_brief` at start, `parley_claim` before editing or exclusive runs, and `parley_handoff`/`parley_leave` at wrap-up.
3. **Reference docs on demand**: Index large design docs in `[[docs]]` inside `.parley/config.toml` rather than pasting them into `AGENTS.md` or `handoff.md`.
4. **Anti-loop consensus**: `parley_propose` caps debate rounds (`max_rounds`, default `3`) and escalates deadlocks to `needs_human` in Tier 1.
