# How `parley` works

This page explains where parley keeps its data, how claims and leases work, and how a brief is put together.

For commands, settings, file formats and MCP tools, see [PROTOCOL.md](PROTOCOL.md). To connect an agent, see [HARNESS_INTEGRATION.md](HARNESS_INTEGRATION.md).

---

## 1. Why not a shared Markdown file

A shared `STATUS.md` or `handoff.md` stops working when several agents use it. (A *harness* is the program an agent runs in, such as Claude Code or Codex.)

1. **Write Races & Lost Updates**: Two agents editing one Markdown file concurrently clobber each other's sections.
2. **Stale Locks & Zombie State**: Crashes, quota exhaustion, or context compaction leave permanent "in progress" locks unless governed by TTL leases.
3. **Unbounded Context Bloat**: Append-only `handoff.md` files grow past 1,000+ lines (40k+ tokens), burying critical live safety rules inside historical noise.
4. **Cross-Lane & Hotspot Collisions**: Shared files (shaders, configs, schemas) and heavy serialized gates (e.g., GPU/UI test suites) collide when agents work in separate worktrees or harnesses without shared resource locks.
5. **Silent Overwrites on Disagreements**: Last-write-wins overwrites lose context when two models disagree on an architectural decision.
6. **Stale Historical Worktree Overhead**: Scanning dozens of old/inactive git worktrees on every brief degrades startup latency.

---

## 2. Design Principles

- **A brief with a size limit**: A full brief aims at 900 tokens and a delta brief at 300 (`[brief]` in the settings). Pinned facts, conflicts and other urgent items are never left out, so a brief can be longer than that.
- **Lease-Based Self-Healing**: Every session and claim has a finite TTL (`active` -> `stale` -> `expired`).
- **Atomic Transactional Mutations**: All live mutations execute via SQLite transactions (`state.db`); durable records use one immutable/atomic file per record.
- **Scoped Reality Reconciliation**: `parley` inspects `git status` only for the caller's worktree and currently active/stale peer worktrees, avoiding dead historical worktree scans.
- **No model, no service**: parley doesn't call an AI model, needs no API key and runs no background process. It opens no network connection itself. There are two exceptions you start yourself: `parley task sync --github` runs GitHub's `gh` program, and `parley mcp --http` listens on a port.

```mermaid
flowchart TB
    subgraph Agents["Agents and people"]
        CC["Claude Code"]
        CX["Codex, Cursor, Antigravity, other MCP clients"]
        SH["Any shell"]
        HU["You"]
    end
    subgraph Core["parley (one program)"]
        HOOKS["parley hook"]
        MCP["parley mcp"]
        CLI["commands"]
        TUI["parley watch"]
    end
    subgraph Storage["On your disk"]
        DB["Live store: .git/parley/state.db"]
        DUR["Records in git: .parley/*.md"]
        REG["List of projects: ~/.parley/registry.json"]
    end
    CC --> HOOKS
    CC --> MCP
    CX --> MCP
    SH --> CLI
    HU --> TUI
    HOOKS --> DB
    MCP --> DB
    CLI --> DB
    TUI --> DB
    DB -->|"--durable, parley promote"| DUR
    DUR -->|"read by brief and status"| DB
    Core --> REG
```

---

## 3. Store Resolution & Hybrid Storage Model

### 3.1 Canonical `project_id` & Live Store Path Resolution

Every repository resolves a canonical `project_id` using this precedence:
1. **`PARLEY_PROJECT`** environment variable.
2. **`project_id`** in `.parley/config.toml`. It names the project, but never selects a shared store.
3. **Normalized Git `origin` remote URL** (`https://github.com/Org/Repo.git` and `git@github.com:org/repo.git` normalize identically to `github.com/org/repo`) -> `<repo>-<8-char-sha256>`.
4. **Git root commit SHA** (`git rev-list --max-parents=0 HEAD`) -> `git-<12-chars>`.
5. **Fallback** -> `<dir_slug>-<8-char-sha256-of-path>`.

Live store path precedence:
1. **`--store <dir>`** CLI flag.
2. **`PARLEY_DIR`** environment variable.
3. **Shared sibling-clone store** (when this clone's path is listed under `[shared_stores]` in your own `~/.parley/config.toml`): `~/.local/share/parley/projects/<store-name>/`. `[storage] mode = "shared"` in a repository's `.parley/config.toml` is ignored with a warning.
4. **`$(git rev-parse --git-common-dir)/parley/`** (default; automatically shared across all local git worktrees while invisible to `git status`). The clone's `enable`/`disable` marker is always here, unless `--store` or `PARLEY_DIR` names another folder.
5. **`<workspace>/.parley/local/`** (only in a folder without Git). `.parley`, `local` and the files in it have to be real folders and files; if one is a link, parley stops with an error that names it.

When the store in this list can't be written to, for example in a sandbox that keeps `.git` read-only, parley stops with exit code `1` and names the folder. It never switches to another store, because agents in different stores don't see each other's claims. Hooks print a warning and let the agent continue, except that strict mode refuses edits it can't check.

### 3.2 Live Local Tier (`state.db`)

- One SQLite database. Every change also adds a row with an increasing number (`seq`) to `events`. [PROTOCOL.md §3](PROTOCOL.md#3-sqlite-schema-statedb) lists the tables.
- Configured with `PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000; PRAGMA synchronous = NORMAL;` with automatic fallback to `journal_mode = DELETE`.
- Atomically projects `brief.md` inside the live store directory for human inspection.

### 3.3 Durable Git-Tracked Tier (`<repo-root>/.parley/`)

```text
<repo-root>/.parley/
├── config.toml                 # Budgets, TTLs, [lanes], [protected], [[docs]], [proposals]
├── decisions/
│   └── <slug>.md               # Durable facts/decisions/pinned invariants
├── tasks/
│   └── <slug>.md               # Shared backlog tasks & cross-lane change requests
├── proposals/
│   └── <ulid>.md               # Consensus proposals & human-escalated decisions
├── handoffs/
│   └── <ulid>.md               # Structured handoff batons
└── local/                      # Gitignored live store of a folder without git
```

- **Read by `brief`, `status`, `board` and the `list` commands** (also over MCP): They compare each file in the four folders with the hash from the last time and read the ones that are new or changed. Deleting a file doesn't remove its record from the live store.
- **File names**: The name is the key or id in lower case, with other characters turned into `-`. When a file with that name belongs to another key (`api.dates` and `api-dates`), the new one gets a short ending, as in `api-dates-1f3a9c02.md`. A record always goes back into its own file.
- **Explicit promote (`parley promote <id>`)**: Promotes any live `fact`, `task`, `handoff`, or `proposal` to `.parley/`.

### 3.4 How an agent finds out about parley

1. **Is parley on for this repository?** It is on after `parley init` or `parley enable`, or when the repository contains `.parley/config.toml`. `parley disable` turns it off for this clone and keeps all data. A store alone doesn't turn it on, and any parley command creates a store. In a folder without git it is on for exactly that folder, not for the folders in it.
2. **Instructions (`parley setup`)**: A block of a few lines in `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, `~/.gemini/GEMINI.md` and `~/.cursor/rules/parley.mdc` tells agents when to use parley.
3. **Hooks (Claude Code only)**: `parley hook` prints nothing and creates nothing where parley is off.
4. **List of projects (`~/.parley/registry.json`)**: `brief`, `join`, `claim` and `leave` note the store folder there for seven days. `parley discover`, `parley_discover` and `parley watch --all` read the list and also look one folder level down. Each store folder has its own entry, also when two clones have the same `project_id`.
5. **Same name after a restart**: An agent keeps its id across sessions ([HARNESS_INTEGRATION.md §1](HARNESS_INTEGRATION.md#1-agent-identity--session-continuity)). A brief warns when the branch has changed or when another agent uses the same checkout.

---

## 4. What parley records

| Primitive | Scope | Purpose | Key Properties |
|---|---|---|---|
| **Session** | Live | Active or recently active agent instance. | `agent_id`, `harness`, `model`, `worktree`, `branch`, `task_id`, `status`, `lease_expires_at` |
| **Claim** | Live | "I'm working on this", for file globs, `lane:<slug>`, `resource:<slug>` or `action:<name>`. A warning by default, refused on overlap in strict mode. | `id`, `agent_id`, `globs[]`, `mode` (`exclusive` \| `shared`), `intent`, `lease_expires_at` |
| **Task** | Hybrid | Shared work item or cross-lane change request. | `id`, `kind` (`task` \| `request`), `title`, `status`, `owner`, `scope[]`, `repro_cmd`, `doc_refs[]` |
| **Fact** | Hybrid | Keyed, supersedable truth, decision, or pinned Tier-1 invariant. | `id`, `key`, `statement`, `scope[]`, `pinned`, `doc_refs[]`, `evidence`, `supersedes_id` |
| **Message** | Live | Targeted, optionally threaded async chat. | `seq`, `id`, `from`, `to[]`, `kind`, `body`, `thread_id`, `reply_to` |
| **Proposal** | Hybrid | Multi-round consensus object with `needs_human` escalation. | `id`, `key`, `title`, `body`, `thread_id`, `votes[]`, `round`, `max_rounds`, `status` |
| **Handoff** | Hybrid | Structured baton-pass across sessions/models. | `id`, `from`, `to`, `summary`, `changed_files[]`, `verified[]`, `remaining[]`, `risks[]` |
| **Hold** | Live | "Do not act on this" for a lane, task or pull request. `parley act` refuses while it stands, except for the one who placed it. | `target`, `reason`, `until` |
| **Action** | Live | Note about something done outside the repository, such as a push or a merge. | `kind`, `target`, `sha`, `note`, `planned` |

parley records what agents report. It doesn't run the commands in `verified`.

A handoff that names an agent is accepted by that agent or a person. Another agent can take it over with `--force --reason "<why>"`; the sender and the addressee get a message. A handoff that names nobody is open to all.

---

## 5. Lanes, Protected Paths & Virtual Resource Claims

- **Named Lanes (`[lanes]` in `.parley/config.toml`)**: `parley claim lane:billing` keeps `lane:billing` AND expands its configured globs (e.g., `src/billing/**`), so claiming a lane automatically conflicts with direct edits to files inside that lane. Glob overlap checks compare literal within-segment prefixes and suffixes (so `tests/maps*.test.js` and `tests/engine*.test.js` stay disjoint), and claims reverse-matching configured lanes with open tasks owned by another peer emit advisory `lane_warnings`. A lane that isn't configured can be claimed too; it then covers no files, and parley warns about it when the repository defines other lanes.
- **Virtual Resources (`resource:<slug>`) & `with-lock`**: Names for things that aren't files, such as `resource:test-suite`, `resource:gpu` or `resource:git-commit`. `parley with-lock resource:test-suite -- <cmd>` runs a command only when nobody else holds the name, and gives it back when the command ends, also when it fails. A claim the agent held before stays. It is refused at once when the name is taken; it doesn't wait.
- **Cross-Project Shared Pools (`[shared_resources."resource:<slug>"]` in your own `~/.parley/config.toml`)**: Opt-in external SQLite WAL store (`store`, `capacity`) allowing independent project roots to share a counted `resource:<slug>` without exposing unrelated task boards, file claims, or messages across projects. If the capacity differs or the store can't be opened, the claim is refused.
- **Full pools**: When all places of a `--capacity` pool are taken, a claim is put in a queue and ends with exit code `5`; with `--strict` it is refused with `3` instead and not queued. A free place is held for the first in the queue, who gets a message, for 5 minutes. After that, or when that agent's session has ended, it is held for the next one, and the first loses its place. In a cross-project pool parley can't see whether a session has ended, so there only the 5 minutes count. An agent that holds a place can always renew it. A claim on the same resource without `--capacity` doesn't use the queue.
- **Protected Hotspots (`[protected]` in `.parley/config.toml`)**: Claiming paths matching `protected.globs` emits a `protected_warnings` alert with the configured coordination note.

---

## 6. Concurrency, Leases & Live Consensus

### 6.1 Lease TTL State Machine

```text
                heartbeat / tool call
               ┌─────────────────────┐
               ▼                     │
  [join] ──▶ active ───────────────▶ stale ───────────────▶ expired
               │      (now > lease)         (now > lease + grace)
               └─────── explicit leave / release ──────▶ released
```

Default TTLs: `session_ttl_seconds = 1200`, `claim_ttl_seconds = 1200`, `stale_grace_seconds = 600`.

### 6.2 Threaded Chat, `parley_wait`, and `Proposal` Escalation

- **Waiting and hints**: Nothing wakes an agent that has ended its turn. While its turn is running, `parley_wait` checks the store every 150 ms for thread/direct replies, proposal changes, matching claim releases (`watch_globs`), or incoming handoffs (`on_handoff`). Mutating MCP calls also attach a lightweight `inbox_hint` whenever unread direct messages, unvoted proposals, or incoming requests arrive past the caller's read cursor.
- **Anti-Loop Escalation, Sub-Agent Scoping & Quorum Hints**: Peers vote `agree`, `counter`, or `object`. Opposing stances increment `round`, and at `max_rounds` the status becomes `needs_human`. Agreement alone doesn't settle a proposal: someone has to ratify it. An agent can do that when an agent other than the author agrees (sub-agents don't count) and no `counter` or `object` vote is open. After an escalation only a person can. A person (`human`, also in the dashboard) can always ratify. Delegated workers pass `parent_agent_id` so they nest under their parent in `parley watch` and do not inflate lead quorum counts. Ratifying preserves the full proposal specification as the keyed `Fact` statement (ignoring conversational vote notes).

---

## 7. How a brief is put together

A brief is filled in this order until the size limit is reached. Tier 1 is always complete, and a message that doesn't fit stays unread and comes with the next brief. The first brief of a new agent shows at most three older broadcasts from the last 24 hours (`initial_broadcast_limit`, `initial_broadcast_hours`). With `--mode delta`, only changes are shown, or one line when there are none.

1. **Tier 1 (Never Truncated)**: Claim `conflicts`, `pinned_facts`, `needs_human` proposals, unread `@me` `blocker` messages.
2. **Tier 2**: Direct unread `@me` messages, `open` proposals, `pending` handoffs, the caller's own open tasks, and `incoming_requests` (cross-lane `kind == "request"` tasks targeting the caller or overlapping their claims/scope).
3. **Tier 3**: Active & `stale` peers with their claims.
4. **Tier 4**: Broadcast/topic messages + remaining open `task` and outbound `request` items.
5. **Tier 5**: Non-pinned active facts + scoped `relevant_docs` pointers from `[[docs]]` in `.parley/config.toml` (only docs whose `scope` overlaps the caller's claims/scope, or empty-scope global docs).
6. **Tier 6**: Scoped Git reality warnings (`unclaimed_dirty`, `foreign_dirty`, `stale_evidence`, `branch_changed`, `shared_worktree` and others, see [PROTOCOL.md §2.5](PROTOCOL.md#25-briefresponse)) across the caller's worktree and active/stale peer worktrees only.

---

## 8. Usage counters

These numbers stay in the local `state.db`. parley doesn't send them anywhere.

- **Counted**: For each command, MCP call and hook, the estimated tokens of request and answer (about four characters per token), and how much longer a brief would have been without its size limit.
- **Estimated**: `parley stats` and `parley watch` also show a figure for avoided rework. It is not measured. It multiplies events such as warnings and accepted handoffs by the fixed weights under `[telemetry]` in `.parley/config.toml`.
- **Reading**: `parley stats [--all] [--since <window>]` opens the store read-only.

---

## 9. Security

[SECURITY.md](../SECURITY.md) describes what parley protects and what it doesn't.

- **Secret scan**: Looks for AWS access keys, GitHub tokens, keys that begin with `sk-`, PEM private keys, `Bearer` tokens and URLs with a password in the texts that agents store, including reported commands and links. It doesn't look at names, such as those of files, claims, tasks and agents, or at files that are read from `.parley/`. A record is checked once more as a whole before it is written to `.parley/`. `--allow-secret-like` doesn't apply there, and a refused record isn't stored at all. Text that its committed file already contains doesn't count. In text that parley composes itself, such as the command line of `with-lock`, the match is replaced instead of refused.
- Supports `reject` (exit code `4`, default), `redact` (`[REDACTED:<kind>]`), or `warn`. `warn` stores the text and prints a warning, which an agent that uses MCP doesn't see.
- **Your settings come from your own file.** Shared stores, shared pools, and a looser secret scan are read only from `~/.parley/config.toml`. A repository's `.parley/config.toml` can make the secret scan stricter, never looser: the stricter of the two files applies.
- **Repository files stay in the repository.** Durable record ids must be plain names, linked files and folders under `.parley/` are not followed, and `parley init` stops before writing anything when one of its target files is a link that leads out of the repository.
- **Hooks step aside on errors.** When a hook cannot run, for example because a config file cannot be parsed, it prints a warning and exits `0`. The edit hook is the exception where claims are strict, or with `--block`: it refuses an edit that it can't check, so that an error doesn't switch strict mode off. If the repository's config can't be parsed, its text decides: a line that sets `enforcement = "strict"` under `[claims]` counts. When parley is missing or crashes, only Claude Code can refuse the edit, and it does so only on request (`parley init --hooks --on-hook-failure block`), because that setting also stops people who don't have parley. `parley setup` never sets it, because its hooks run in every repository. A setting that parley doesn't know gives a warning and has no other effect. Commands you type report the broken file as an error, and `parley enable` / `parley disable` work without reading either config file.
