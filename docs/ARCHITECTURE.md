# `parley` Architecture Specification

This document defines the architecture, data model, concurrency semantics, and operational guarantees of `parley`.

For wire formats, CLI flags, and MCP tool schemas, see [PROTOCOL.md](PROTOCOL.md). For per-harness wiring, see [HARNESS_INTEGRATION.md](HARNESS_INTEGRATION.md).

---

## 1. Problem & Failure Modes

Naive file-based coordination (such as a shared `STATUS.md` or `handoff.md`) breaks down quickly when independent agents work across harnesses:

1. **Write Races & Lost Updates**: Two agents editing one Markdown file concurrently clobber each other's sections.
2. **Stale Locks & Zombie State**: Crashes, quota exhaustion, or context compaction leave permanent "in progress" locks unless governed by TTL leases.
3. **Unbounded Context Bloat**: Append-only `handoff.md` files grow past 1,000+ lines (40k+ tokens), burying critical live safety rules inside historical noise.
4. **Cross-Lane & Hotspot Collisions**: Shared files (shaders, configs, schemas) and heavy serialized gates (e.g., GPU/UI test suites) collide when agents work in separate worktrees or harnesses without shared resource locks.
5. **Silent Overwrites on Disagreements**: Last-write-wins overwrites lose context when two models disagree on an architectural decision.
6. **Stale Historical Worktree Overhead**: Scanning dozens of old/inactive git worktrees on every brief degrades startup latency.

---

## 2. Design Principles

- **Zero-Guessing Bounded Brief**: Reading coordination state fits inside a deterministic token budget (~900 tokens full, ~50–150 tokens delta) while preserving pinned Tier-1 safety invariants and surfacing scoped `[[docs]]` reference pointers on demand.
- **Lease-Based Self-Healing**: Every session and claim has a finite TTL (`active` -> `stale` -> `expired`).
- **Atomic Transactional Mutations**: All live mutations execute via SQLite transactions (`state.db`); durable records use one immutable/atomic file per record.
- **Scoped Reality Reconciliation**: `parley` inspects `git status` only for the caller's worktree and currently active/stale peer worktrees, avoiding dead historical worktree scans.
- **Deterministic Core, Zero Embedded LLM**: Fast (`<5ms` hook latency), zero-daemon, zero-network, and zero API key dependencies.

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

When the store in this list can't be written to, for example in a sandbox that keeps `.git` read-only, parley stops with exit code `1` and names the folder. It never switches to another store, because agents in different stores don't see each other's claims. Hooks print a warning and let the agent continue.

### 3.2 Live Local Tier (`state.db`)

- Single SQLite database storing `events` (monotonic integer `seq`), `sessions`, `claims`, `tasks`, `facts`, `messages`, `proposals`, `handoffs`, `cursors`, and `durable_ingest`.
- Configured with `PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000; PRAGMA synchronous = NORMAL;` with automatic fallback to `journal_mode = DELETE`.
- Atomically projects `brief.md` inside the live store directory for human inspection.

### 3.3 Durable Git-Tracked Tier (`<repo-root>/.parley/`)

```text
<repo-root>/.parley/
├── config.toml                 # Budgets, TTLs, [lanes], [protected], [[docs]], [proposals]
├── decisions/
│   └── <slug>.md               # Durable facts/decisions/pinned invariants
├── tasks/
│   └── <id>.md                 # Shared backlog tasks & cross-lane change requests
├── proposals/
│   └── <ulid>.md               # Consensus proposals & human-escalated decisions
├── handoffs/
│   └── <ulid>.md               # Structured handoff batons
└── local/                      # Gitignored live store of a folder without git
```

- **Ingest-on-read**: `parley brief` / `parley status` checks file SHA-256 hashes against `durable_ingest` and upserts new or updated `.parley/**/*.md` files in O(1) when unchanged.
- **Explicit promote (`parley promote <id>`)**: Promotes any live `fact`, `task`, `handoff`, or `proposal` to `.parley/`.

### 3.4 Five-Layer Zero-Prompt Discovery & Machine Registry

1. **Repo Enablement Gate (`<store_dir>/enabled` / `disabled`)**: `parley init` enables the repo across all worktrees automatically; `parley enable` / `parley disable` flips auto-join without deleting state. Repositories with existing `state.db` data auto-enable while uninitialized repos stay invisible.
2. **Global Micro-Rules (`parley setup`)**: Installs a 4-line managed block in `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, `~/.gemini/GEMINI.md`, and `~/.cursor/rules/parley.mdc` so agents check for coordination cues when announced or when `.parley/` exists, and stay silent in solo repos.
3. **Silent-When-Solo Lifecycle Hooks (`parley hook`)**: Checks enablement without creating directories (`state.db` is never touched on solo unenabled repos); emits zero stdout on solo repos and activates brief/conflict/unread-inbox/leave hooks when coordinated.
4. **Machine Registry & Orchestrator Discovery (`~/.parley/registry.json`)**: `brief`, `join`, `claim`, and `leave` refresh a 7-day machine-wide registry cache, with one entry per store folder, so two projects with the same `project_id` keep separate entries; `parley discover`, `parley_discover`, and `parley watch --all` also probe depth-1 child repos read-only.
5. **Identity Continuity & Worktree Guardrails**: CLI and MCP share persisted harness identity inference, and MCP `initialize` reads `clientInfo.name`. `brief` emits `branch_changed` and `shared_worktree` reality warnings when active peers share a working tree or switch branches.

---

## 4. Seven Core Primitives

| Primitive | Scope | Purpose | Key Properties |
|---|---|---|---|
| **Session** | Live | Active or recently active agent instance. | `agent_id`, `harness`, `model`, `worktree`, `branch`, `task_id`, `status`, `lease_expires_at` |
| **Claim** | Live | Soft or guarded lock over file globs, `lane:<slug>`, or `resource:<slug>`. | `id`, `agent_id`, `globs[]`, `mode` (`exclusive` \| `shared`), `intent`, `lease_expires_at` |
| **Task** | Hybrid | Shared work item or cross-lane change request. | `id`, `kind` (`task` \| `request`), `title`, `status`, `owner`, `scope[]`, `repro_cmd`, `doc_refs[]` |
| **Fact** | Hybrid | Keyed, supersedable truth, decision, or pinned Tier-1 invariant. | `id`, `key`, `statement`, `scope[]`, `pinned`, `doc_refs[]`, `evidence`, `supersedes_id` |
| **Message** | Live | Targeted, optionally threaded async chat. | `seq`, `id`, `from`, `to[]`, `kind`, `body`, `thread_id`, `reply_to` |
| **Proposal** | Hybrid | Multi-round consensus object with `needs_human` escalation. | `id`, `key`, `title`, `body`, `thread_id`, `votes[]`, `round`, `max_rounds`, `status` |
| **Handoff** | Hybrid | Structured baton-pass across sessions/models. | `id`, `from`, `to`, `summary`, `changed_files[]`, `verified[]`, `remaining[]`, `risks[]` |

---

## 5. Lanes, Protected Paths & Virtual Resource Claims

- **Named Lanes (`[lanes]` in `.parley/config.toml`)**: `parley claim lane:quest-data` keeps `lane:quest-data` AND expands its configured globs (e.g., `src/rpg/data/**`), so claiming a lane automatically conflicts with direct edits to files inside that lane. Glob overlap checks compare literal within-segment prefixes and suffixes (so `tests/maps*.test.js` and `tests/engine*.test.js` stay disjoint), and claims reverse-matching configured lanes with open tasks owned by another peer emit advisory `lane_warnings`.
- **Virtual Resources (`resource:<slug>`) & `with-lock`**: Non-file exclusive locks such as `resource:full-gate`, `resource:godot-gpu`, or `resource:git-commit` serialize heavy test runs, commits, or shared hardware across harnesses and sibling clones sharing `PARLEY_DIR`. `parley with-lock resource:full-gate -- <cmd>` guarantees lock release even when the wrapped command fails.
- **Cross-Project Shared Pools (`[shared_resources."resource:<slug>"]` in your own `~/.parley/config.toml`)**: Opt-in external SQLite WAL store (`store`, `capacity`) allowing independent project roots to share counted `resource:<slug>` admission and FIFO wakeups without exposing unrelated task boards, file claims, or messages across projects. Capacity mismatches or unavailable stores fail closed instead of allocating from a private local copy.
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

- **Threaded Chat, `parley_wait`, and `inbox_hint`**: `parley_wait` blocks efficiently (150 ms SQLite poll) for thread/direct replies, proposal changes, matching claim releases (`watch_globs`), or incoming handoffs (`on_handoff`). Mutating MCP calls also attach a lightweight `inbox_hint` whenever unread direct messages, unvoted proposals, or incoming requests arrive past the caller's read cursor.
- **Anti-Loop Escalation, Sub-Agent Scoping & Quorum Hints**: Peers vote `agree`, `counter`, or `object`. Opposing stances increment `round` and auto-escalate to `needs_human` at `max_rounds`. Delegated workers pass `parent_agent_id` so they nest under their parent in `parley watch` and do not inflate lead quorum counts. Ratifying preserves the full proposal specification as the keyed `Fact` statement (ignoring conversational vote notes).

---

## 7. Token-Budgeted 6-Tier Brief & Scoped Docs

1. **Tier 1 (Never Truncated)**: Claim `conflicts`, `pinned_facts`, `needs_human` proposals, unread `@me` `blocker` messages.
2. **Tier 2**: Direct unread `@me` messages, `open` proposals, `pending` handoffs, and `incoming_requests` (cross-lane `kind == "request"` tasks targeting the caller or overlapping their claims/scope).
3. **Tier 3**: Active & `stale` peers with their claims.
4. **Tier 4**: Broadcast/topic messages + remaining open `task` and outbound `request` items.
5. **Tier 5**: Non-pinned active facts + scoped `relevant_docs` pointers from `[[docs]]` in `.parley/config.toml` (only docs whose `scope` overlaps the caller's claims/scope, or empty-scope global docs).
6. **Tier 6**: Scoped Git reality warnings (`unclaimed_dirty`, `foreign_dirty`, `stale_evidence`, `branch_changed`, `shared_worktree`) across the caller's worktree and active/stale peer worktrees only.

---

## 8. Token Spend & Coordination Impact Telemetry

- **Exact Spend & Compression Accounting**: Every MCP, CLI, and enabled hook call records request/response tokens (`~4 chars/token`) plus brief pre-truncation/unscoped `unbounded_tokens` and `saved_tokens_exact = unbounded - bounded`, alongside inefficiency counters (`empty_briefs`, `wait_timeouts`, `truncated_briefs`).
- **Positive Impact Signals**: Captures `silent_hook_checks` (solo or conflict-free hooks emitting zero stdout), `docs_filtered_out`, prevented conflicts, accepted cross-peer handoffs, delivered cross-peer pinned facts/messages/requests, `stop_inbox_catches`, reality warnings, and ratified proposals. Avoided rework is modeled separately via `[telemetry]` weights in `.parley/config.toml` so exact vs. modeled ROI stay transparent.
- **Read-Only Historical Backfill & Dashboards**: `parley stats [--all] [--since <window>]` and `parley watch` open `state.db` read-only and backfill older pre-telemetry events from the `events` log when live telemetry is absent or partial.

---

## 9. Security & Secret Hygiene

- Scans `statement`, `body`, `title`, `acceptance`, `repro_cmd`, `summary`, `remaining`, `risks`, and `note` fields against AWS keys, GitHub tokens, OpenAI/Anthropic keys, PEM private keys, `Bearer` tokens, and credentialed URLs.
- Supports `reject` (exit code `4`, default), `redact` (`[REDACTED:<kind>]`), or `warn`.
- **Your settings come from your own file.** Shared stores, shared pools, and a looser secret scan are read only from `~/.parley/config.toml`. A repository's `.parley/config.toml` can make the secret scan stricter, never looser: the stricter of the two files applies.
- **Repository files stay in the repository.** Durable record ids must be plain names, linked files and folders under `.parley/` are not followed, and `parley init` stops before writing anything when one of its target files is a link that leads out of the repository.
- **Hooks step aside on errors.** When a hook cannot run, for example because a config file cannot be parsed, it prints a warning and exits `0`. Conflicts blocked on purpose (`--block`, strict mode) still block. Commands you type report the broken file as an error, and `parley enable` / `parley disable` work without reading either config file.
