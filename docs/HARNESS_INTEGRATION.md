# Connecting agents to `parley`

`parley setup` connects **Claude Code**, **Codex**, **Antigravity** and **Cursor**. Any other program that can start an MCP server can use `parley mcp`, and any agent with a shell can use the commands. (A *harness* is the program an agent runs in.)

---

## 1. Agent Identity & Session Continuity

Every agent has a name, its `agent_id`. parley picks one and remembers it, so that an agent keeps its claims, messages and handoffs after a restart or when its conversation is compacted. The name is a label, not a login: any program that can write to the store can use any name.

### 1.1 `agent_id` Resolution Order

1. `--agent <id>`, or the `agent_id` parameter of an MCP tool.
2. The environment variable `PARLEY_AGENT_ID` (recommended for scripts and CI).
3. In a shell command without `--agent` and `--harness`: the Claude Code window that started it, otherwise the only active agent in this worktree. Agents that parley doesn't know the harness of (`other`) don't count here. This way `parley with-lock` in an agent's shell acts as that agent.
4. The name remembered for this worktree and harness (`<store>/identities/<worktree_hash>-<harness>.json`). At first use it is `<harness>-<worktree_slug>-<short_hash>`, for example `codex-wt-auth-f90e`. The harness comes from `--harness`, `PARLEY_HARNESS`, Claude Code's own variables, or the name an MCP client gives.

**When you type commands yourself,** rule 3 applies to you too. With exactly one such agent active, a plain `parley msg` is sent in its name, `parley release` gives up its claims and `parley leave` ends its session. Add `--agent human`, or set `PARLEY_AGENT_ID=human` in your terminal.

**Several Claude Code windows in one checkout** are several agents. The first live window has the checkout's id from step 4; each further one gets that id with a suffix (`claude-code-repo-90b0-3fc4`). Its hooks, shell commands and stdio MCP server all resolve to the same id, also after `/clear`, `/compact` and when the session is resumed later. When the first window has closed, the next new one continues under the checkout's id, with its messages, tasks and handoffs.

This needs Claude Code 2.1.214 or newer, which sets `CLAUDE_PID` and `CLAUDE_CODE_SESSION_ID`. Older versions, other harnesses and clients of `parley mcp --http` share one id per checkout and harness; give each its own `--agent` or `PARLEY_AGENT_ID` there. One session opened in two windows at once counts as one agent, and so do the subagents of a window unless they pass an `agent_id`. After upgrading parley from 0.7 or older, restart open Claude Code windows: their MCP servers keep the shared id until then.

### 1.2 Surviving Context Compaction

When a long-running agent compacts its conversation history, recovery requires **one call**:

- Calling `parley_brief` (or `parley brief`) with the same `agent_id` renews the existing session lease, preserves active claims, and returns pinned invariants, conflicts, unread threads, and reality warnings in ~600–900 tokens.
- Harnesses with lifecycle hooks (e.g., Claude Code `SessionStart` on `compact`) add a brief automatically right after compaction.

---

## 2. Harness Integration Matrix

| Harness | Connected by | Brief at the start | Checks |
|---|---|---|---|
| **Claude Code** | `parley setup`: MCP server, instructions, skill, hooks | Automatic, by a hook | Automatic, by hooks: claims before an edit, messages during a turn and before it stops |
| **Codex (CLI)** | `parley setup`: MCP server, instructions, skill | The agent has to follow the instructions | None. Shell commands need the [sandbox setting](#32-codex-cli--cloud) |
| **Codex (Cloud)** | `AGENTS.md`, and `parley` if you install it there | The agent has to follow the instructions | None. Sees only what is committed in `.parley/` |
| **Antigravity** | `parley setup`: MCP server, instructions, skill | The agent has to follow the instructions | None |
| **Cursor** | `parley setup`: MCP server, rule | The agent has to follow the instructions | None |
| **Other MCP clients** | Your own entry for `parley mcp` | The agent has to follow the instructions | None |
| **Shell only** | The commands, and the block in `AGENTS.md` | The agent has to follow the instructions | None |

The git pre-commit check ([§5](#5-optional-git-check)) works with every agent.

---

## 3. Per-Harness Setup

### 3.0 One-Command Global Installation (`parley setup`)

```bash
parley setup
parley doctor --global
```

The first command connects the agents it finds in your home folder (Antigravity, Codex and Claude Code if it finds none). `--claude`, `--codex`, `--antigravity` and `--cursor` pick them by hand, and `--dry-run` only shows the changes. The second command shows what is installed.

`parley setup` copies the program to `~/.local/bin/parley` (not with `--no-install-bin`) and configures:
- **Antigravity**: `~/.gemini/config/mcp_config.json`, `~/.gemini/config/skills/parley/SKILL.md`, and 4-line rule in `~/.gemini/GEMINI.md`
- **Codex**: `~/.codex/config.toml` (`[mcp_servers.parley]`, comment-preserving), `~/.agents/skills/parley/SKILL.md`, and 4-line rule in `~/.codex/AGENTS.md`
- **Claude Code**: `~/.claude.json` (`mcpServers.parley`), `~/.claude/skills/parley/SKILL.md`, 4-line rule in `~/.claude/CLAUDE.md`, and hooks in `~/.claude/settings.json` (`SessionStart`, `PreToolUse`, `Stop`, `Notification`, `SessionEnd`) that do nothing in repositories without parley
- **Cursor**: `~/.cursor/mcp.json` (`mcpServers.parley`) and `~/.cursor/rules/parley.mdc`

Pass `--no-global-rules` or `--no-global-hooks` to skip installing global rules or global Claude hooks, or `--uninstall` to remove parley's entries. Your own rules and other hooks stay, and so does the program in `~/.local/bin`. Restart open agent sessions after `setup`.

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
2. **Hooks**. `parley setup` installs all of the following in `~/.claude/settings.json`, for you in every repository. `parley init --hooks` writes the same ones to the repository's `.claude/settings.json`, for everybody who works there. They call `parley` by its plain name, so it has to be in the search path; without it Claude Code reports a failed hook and goes on, unless you [ask it to refuse the edit](#when-the-edit-hook-fails). With both files, each brief and message still appears once. `parley doctor` shows which hooks are installed where.
   - **`SessionStart`** (including post-compaction): Runs `parley hook session-start --harness claude-code`. Silent, and creates nothing, in repositories where parley is off. Claude Code adds a `SessionStart` hook's plain stdout to the model's context.
   - **`PreToolUse` (`Edit|Write|MultiEdit|NotebookEdit`)**: Runs `parley hook pre-edit --harness claude-code`. Checks the target path from the stdin payload against peers' exclusive claims. A conflict is added to the model's context once per conflict (repeated after 15 minutes if it still holds); with `--block`, or with `enforcement = "strict"` in `.parley/config.toml`, the edit is refused instead. Changes made through a shell command are not checked.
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
   - **Errors.** When a hook cannot run, for example because a config file cannot be parsed, it prints a warning and exits `0`, so the agent keeps working. In strict mode and with `--block`, the edit hook refuses the edit instead, see [below](#when-the-edit-hook-fails).
   - **Manual runs.** Without a Claude Code payload on stdin (`parley hook pre-tool` in a terminal, or `pre-edit --file <path>`), hooks print plain `PARLEY …` lines every time and `pre-edit --block` exits `3`.
   - Verified against Claude Code 2.1.341 (December 2026): a headless session quoted the edit-conflict context and the Stop hand-back, and `--block` refused the edit. With plain-text hook output the same session saw nothing and the edit went through.
3. **`CLAUDE.md`**: Managed snippet generated by `parley init`.

#### When the edit hook fails

This matters only with `enforcement = "strict"`. Where claims only warn, a failing hook never stops an edit.

| What happens | Strict claims | Strict claims, with `--on-hook-failure block` |
|---|---|---|
| parley runs but can't check the edit, for example because a config file is broken or the store can't be read | Refused, and the agent is told why | Refused, and the agent is told why |
| parley is missing, crashes or takes too long | The edit goes through | Refused by Claude Code 2.1.295 or newer |

- **Repairs.** Edits to the repository's `.parley/config.toml` go through when they can't be checked, so an agent can repair the file. `parley disable` switches the hooks off for your clone.
- **A config file that can't be parsed.** parley looks for the line `enforcement = "strict"` under `[claims]` in its text. If that line itself is damaged, parley can't tell that the repository is strict, and the edit goes through with a warning.
- **Missing parley.** To have Claude Code refuse edits then too, run this in the repository:
  ```bash
  parley init --hooks --on-hook-failure block
  ```
  It adds `"onFailure": "block"` to the edit hook in `.claude/settings.json`. Once you commit that file, **people who don't have parley can't edit files with Claude Code in this repository**, so agree on it first. `--on-hook-failure continue` takes it out again. Without the option, `parley init --hooks` leaves the setting as it is. `parley init --uninstall` removes it with the hook.
- `parley setup` never adds this setting, because its hooks run in every repository.
- Claude Code versions before 2.1.295 ignore the setting, and the hook works there as before.
- `parley doctor` shows what applies in a strict repository.
- Tested with Claude Code 2.1.294 and 2.1.357 (January 2027), without a person at the keyboard (`claude -p`).

### 3.2 Codex (CLI & Cloud)

1. **MCP Config (`~/.codex/config.toml`)**:
   ```toml
   [mcp_servers.parley]
   command = "parley"
   args = ["mcp", "--harness", "codex"]
   ```
2. **`AGENTS.md`**: Managed snippet instructing Codex to call `parley_brief` (or `parley brief`) before exploring.
3. **Local sandbox**: by default Codex keeps `.git` read-only for shell commands, and the store is in `.git/parley`. `parley claim`, `parley with-lock` and other commands that an agent runs in its shell then stop with an error that names the folder. To allow only that folder, add its full path to `~/.codex/config.toml`:
   ```toml
   [sandbox_workspace_write]
   writable_roots = ["/path/to/repo/.git/parley"]
   ```
   For a linked worktree, use the main repository's `.git/parley`. `parley doctor` shows the path. Without this setting an agent can't use `with-lock`, because there is no MCP tool for it. Tested on macOS with Codex 0.163.0.
4. **Codex Cloud / Remote Sandboxes**:
   - Ingests committed files under `<repo-root>/.parley/{decisions,tasks,handoffs,proposals}/`.
   - Emits durable handoffs (`parley handoff create --durable ...`) and commits them alongside PR branch changes.

### 3.3 Antigravity and Cursor

`parley setup` does everything. To connect one by hand, register the command `parley mcp --harness antigravity` or `parley mcp --harness cursor` as an MCP server. `parley init --skill` adds parley's skill to a repository as `.agents/skills/parley/SKILL.md`.

### 3.4 Agents with only a shell

Quote patterns such as `"src/billing/**"`. Otherwise the shell replaces them with the files that exist now, or zsh stops with `no matches found`.

```bash
parley brief --harness other --format md
parley claim "src/billing/**" resource:full-gate --intent "Refactor invoice tax calculation"
parley fact billing.rounding "All currency math uses integer cents." --scope "src/billing/**" --pinned
parley propose create --key billing.tax --title "Round per line" --body "Apply rounding per line item"
parley handoff create --summary "Rounding fixed in invoices" --verified-cmd "pytest tests/billing" --verified-exit 0 --durable
parley leave
```

---

## 4. `parley init`

`parley init` switches parley on for a repository. It adds this block to `AGENTS.md`, and to `CLAUDE.md` if that file exists or `--hooks` is given, and an entry to `.mcp.json`. Your own text in these files stays. You can run it again at any time.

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
| `--hooks` | Install the Claude Code hooks ([§3.1](#31-claude-code-global--per-repo-hooks)) in `.claude/settings.json` and the git check ([§5](#5-optional-git-check)). Run it again to bring older hooks up to date; options you added to a command, such as `--block`, stay. |
| `--on-hook-failure block` | With `--hooks`, and only where claims are strict: Claude Code refuses edits when parley is missing or crashes ([§3.1](#when-the-edit-hook-fails)). `continue` undoes it. |
| `--skill` | Write `.agents/skills/parley/SKILL.md`. |
| `--uninstall` | Remove `<!-- parley:start -->`...`<!-- parley:end -->` blocks, `.mcp.json` entry, hooks, and skill while preserving `.parley/` durable data unless `--purge` is passed, which also deletes the live store. Files that `init` created stay, even if nothing else is in them. |

---

In a folder without git, `parley enable` and `parley init` switch parley on for exactly that folder, not for the folders in it.

---

## 5. Optional git check

`parley init --hooks` also adds a check to `.git/hooks/pre-commit`. It runs `parley hook pre-commit`, which compares the files of the commit with the claims of other agents. A renamed file counts under its old and its new name.

- By default it warns, and the commit goes ahead. With `enforcement = "strict"` it stops the commit. `PARLEY_FORCE=1 git commit` skips the check once.
- If the check itself can't run, for example because a config file can't be read, it prints a note and the commit goes ahead. Where parley is off, it does nothing.
- The check stands between `# parley:start` and `# parley:end`. Your own lines around it stay when you run `parley init --hooks` or `--uninstall` again.
- parley doesn't change a hook that something else wrote, or a hooks folder that git's `core.hooksPath` names, as tools like husky set it. `parley init --hooks` then prints the line to add there yourself:
  ```sh
  parley hook pre-commit || [ $? -ne 3 ] || exit 3
  ```
- `parley doctor` says whether the check is installed, and whether it is from an earlier version. `parley init --hooks` updates it.

**When you commit yourself.** If exactly one agent with a known harness, such as Claude Code or Codex, is active in the worktree, parley can't tell your commit from that agent's own ([§1.1](#11-agent_id-resolution-order)). It then doesn't stop the commit, also in strict mode. If the commit has files that the agent has claimed, it prints a note. With `PARLEY_AGENT_ID=human` your commit is checked against that agent's claims too.

---

## 6. Advice for your own instructions

1. **Short instructions**: Keep the `AGENTS.md` / `CLAUDE.md` managed block under 10 lines.
2. **Three steps are enough**: `parley_brief` at start, `parley_claim` before editing or exclusive runs, and `parley_handoff`/`parley_leave` at wrap-up.
3. **Reference docs on demand**: Index large design docs in `[[docs]]` inside `.parley/config.toml` rather than pasting them into `AGENTS.md` or `handoff.md`.
4. **No endless debates**: `parley_propose` caps debate rounds (`max_rounds`, default `3`) and then marks the proposal `needs_human`, which every brief shows first.
