# `parley` Protocol & Schema Specification

This document specifies the data formats, SQLite schema, durable Markdown formats, `parley` CLI contract, and stdio MCP tool schemas.

---

## 1. Identifier, Timestamp & Target Conventions

- **Record IDs**: Crockford Base32 **ULIDs** (`01JF9X3M8Q7V4K2P9Z8N6R1W0T`).
- **Agent IDs**: Lowercase slug resolved from `--agent`, `PARLEY_AGENT_ID`, persisted identity, or `<harness>-<worktree_slug>-<short_hash>`.
- **Timestamps**: RFC 3339 / ISO-8601 UTC (`2026-12-02T08:00:00Z`).
- **Claim Targets**:
  - Repo-relative POSIX paths/globs (`src/auth/**`, `src/auth/jwt.ts`) — `..` traversal rejected.
  - Named lanes (`lane:<slug>`) — expanded using `[lanes]` in `.parley/config.toml`.
  - Virtual resources (`resource:<slug>`) — exact-match exclusive/shared locks (e.g., `resource:full-gate`).

---

## 2. Canonical JSON Schemas

### 2.1 `Task` (`kind`: `"task"` | `"request"`)

```json
{
  "id": "REQ-HORN-01",
  "kind": "request",
  "title": "Add low ship's horn SFX for sea Edge tow",
  "status": "open",
  "owner": "src/audio",
  "scope": ["src/audio/**"],
  "repro_cmd": "tools/run.sh 120 -- --setup=skiff_edge --player",
  "depends_on": [],
  "acceptance": "Horn plays when lanterns tow the hero home",
  "doc_refs": ["docs/AUDIO.md#SFX"],
  "durable": true,
  "updated_at": "2026-12-02T08:00:00Z",
  "updated_by": "codex-coast-a1b2"
}
```

### 2.2 `Fact` (supports `pinned: true` and `doc_refs[]`)

```json
{
  "id": "01JF9X5A1B2C3D4E5F6G7H8J9K",
  "key": "save.live",
  "statement": "Never run plain `godot --path .`; always pass `--setup=` or `--smoke`.",
  "scope": [],
  "evidence": null,
  "doc_refs": ["docs/DEV.md#Run"],
  "pinned": true,
  "author": "claude-orch",
  "supersedes_id": null,
  "superseded_by": null,
  "durable": true,
  "created_at": "2026-12-02T08:00:00Z"
}
```

### 2.3 `Message` (supports `thread_id` and `reply_to`)

```json
{
  "seq": 45,
  "id": "01JF9X60000000000000000001",
  "from": "codex-wt1-f90e",
  "to": ["@claude-rev", "#render"],
  "kind": "question",
  "body": "Split voxel_actor.gdshader or bump global buffer_size?",
  "refs": ["src/render/shaders/voxel.gdshader"],
  "thread_id": "prop-01jf9x8a",
  "reply_to": null,
  "created_at": "2026-12-02T08:01:00Z"
}
```

### 2.4 `Proposal`

```json
{
  "id": "01JF9X8A1B2C3D4E5F6G7H8J9K",
  "key": "render.fx_status",
  "title": "Split voxel_actor.gdshader for fx_status",
  "body": "Keep static terrain on voxel.gdshader and move instance uniform vec4 fx_status to voxel_actor.gdshader.",
  "author": "codex-wt1-f90e",
  "thread_id": "prop-01jf9x8a1b",
  "scope": ["src/render/shaders/voxel.gdshader", "project.godot"],
  "doc_refs": ["docs/RENDER.md#Shaders"],
  "votes": [
    { "agent_id": "codex-wt1-f90e", "stance": "agree", "note": "author", "ts": "2026-12-02T08:01:00Z" }
  ],
  "round": 1,
  "max_rounds": 3,
  "status": "open",
  "durable": true,
  "created_at": "2026-12-02T08:01:00Z",
  "updated_at": "2026-12-02T08:01:00Z"
}
```

- `votes[].stance`: `"agree"` | `"counter"` | `"object"`
- `status`: `"open"` | `"ratified"` | `"needs_human"` | `"withdrawn"`
- Voting returns a `ProposalVoteOutcome` (`proposal`, optional `ratified_fact`, `quorum_reached`, optional `hint` when all active peers agree and ratification can be finalized).

### 2.5 `BriefResponse`

Includes `agent_id`, `mode`, `cursor`, `next_cursor`, `estimated_tokens`, `truncated`, `omitted`, `conflicts`, `pinned_facts`, `open_proposals`, `peers`, `unread_messages`, `pending_handoffs`, `incoming_requests`, `tasks`, `facts`, `relevant_docs`, and `reality_warnings` (kinds: `unclaimed_dirty`, `foreign_dirty`, `stale_evidence`, `branch_changed`, `shared_worktree`).

Live enablement uses marker files `<store_dir>/enabled` or `<store_dir>/disabled`, and branch transitions emit `session.branch_changed` events.

---

## 3. SQLite Schema (`state.db`)

Core tables:
- `meta(key, value)`
- `events(seq, id, ts, actor, type, entity_id, payload)`
- `sessions(agent_id, harness, model, worktree, branch, task_id, status, summary, joined_at, last_seen_at, lease_expires_at)`
- `claims(id, agent_id, worktree, globs_json, mode, intent, status, created_at, lease_expires_at)`
- `tasks(id, kind, title, status, owner, scope_json, repro_cmd, depends_on_json, acceptance, doc_refs_json, durable, updated_at, updated_by)`
- `facts(id, key, statement, scope_json, evidence_json, doc_refs_json, pinned, author, supersedes_id, superseded_by, durable, created_at)`
- `messages(seq, id, sender, to_json, kind, body, refs_json, thread_id, reply_to, created_at)`
- `proposals(id, key, title, body, author, thread_id, scope_json, doc_refs_json, votes_json, round, max_rounds, status, durable, created_at, updated_at)`
- `handoffs(id, sender, recipient, task_id, branch, summary, payload_json, status, durable, created_at, accepted_by)`
- `cursors(agent_id, last_seq, updated_at)`
- `durable_ingest(rel_path, sha256, ingested_at)`
- `telemetry(id, ts, agent_id, harness, surface, op, request_tokens, response_tokens, unbounded_tokens, saved_tokens_exact, outcome, signals_json)`
- `workers(id, agent_id, harness, model, role, capabilities_json, parent_agent_id, workspace, branch, thread_id, task_id, native_session_id, pid, status, turns, permission_mode, last_prompt, last_output, last_error, log_path, created_at, updated_at)`

---

## 4. Durable File Formats (`<repo-root>/.parley/`)

### 4.1 `.parley/config.toml`

```toml
schema_version = 2

[leases]
session_ttl_seconds = 1200
claim_ttl_seconds = 1200
stale_grace_seconds = 600

[brief]
default_max_tokens = 900
delta_max_tokens = 300
git_cache_ttl_seconds = 5

[claims]
enforcement = "advisory"

[proposals]
default_max_rounds = 3

[lanes]
quest-data = ["src/rpg/data/**"]

[protected]
globs = ["src/render/shaders/voxel.gdshader", "project.godot"]
note = "Orchestrator hotspot — coordinate or open a proposal before editing"

[[docs]]
path = "docs/DEV.md"
section = "Test suites"
summary = "Full gate stages, --quick flags, and timing budgets"
scope = []

[telemetry]
tokens_per_conflict = 2500
tokens_per_handoff = 1500
tokens_per_fact = 600
tokens_per_message = 400
tokens_per_reality_warning = 800
tokens_per_proposal = 1200
```

Durable records are written as one YAML-frontmatter Markdown file per record under:
- `.parley/decisions/<slug>.md`
- `.parley/tasks/<slug>.md`
- `.parley/proposals/<ulid>.md`
- `.parley/handoffs/<ulid>.md`

---

## 5. CLI Specification (`parley`)

Global flags: `--format md|json`, `--agent <id>`, `--store <path>`, `--harness <name>`.

| Command | Purpose & Key Flags |
|---|---|
| `parley setup` | Global one-command installer into Antigravity, Codex, Claude Code, and Cursor (`--claude`, `--codex`, `--antigravity`, `--cursor`, `--no-global-rules`, `--no-global-hooks`, `--dry-run`, `--uninstall`). |
| `parley init` | Bootstrap per-repo store, `AGENTS.md`/`CLAUDE.md`, `.mcp.json`, `--durable`, `--hooks`, `--skill`, `--dry-run`, `--uninstall`, `--purge`. |
| `parley enable` / `disable` | Mark repo enabled or opted out of MCP/hook auto-join across all worktrees (`<store_dir>/enabled\|disabled`). |
| `parley discover` | Discover Parley-coordinated repositories near a path and across `~/.parley/registry.json` (`--all`, `--home`) without initializing new stores. |
| `parley hook` | Silent-when-solo harness lifecycle hooks (`session-start`, `pre-edit [--file <p>] [--block]`, `stop`, `session-end`). Exits `0` silently on solo repos. |
| `parley brief` | Join/renew session and print 6-tier bounded brief (`--mode full\|delta`, `--since-seq`, `--max-tokens`, `--scope`, `--model`, `--task`, `--summary`, `--ack`/`--no-ack`). |
| `parley join` | Explicit session join/heartbeat. |
| `parley claim <target>...` | Acquire/check claims for globs, `lane:<slug>`, or `resource:<slug>` (`--mode`, `--intent`, `--ttl`, `--force`, `--strict`, `--check-only`). |
| `parley release [<target>...\|--all]` | Release claims. |
| `parley task <add\|update\|list>` | Manage tasks and cross-lane requests (`--kind task\|request`, `--scope`, `--repro-cmd`, `--doc-ref`, `--durable`). |
| `parley fact <key> <statement>` | Record/supersede fact (`--scope`, `--pinned`, `--doc-ref`, `--evidence-cmd`, `--commit`, `--passed`, `--durable`). |
| `parley msg <body...>` | Send targeted/threaded message (`--to`, `--kind`, `--ref`, `--thread`, `--reply-to`). |
| `parley propose <create\|vote\|list>` | Open proposal (`--key`, `--title`, `--body`, `--max-rounds`, `--durable`) or vote (`--stance agree\|counter\|object`, `--note`, `--escalate`, `--ratify`). |
| `parley wait` | Block up to `--timeout` seconds for thread/direct messages, proposal updates, `--watch-glob` claim releases, or `--on-handoff` arrivals. |
| `parley handoff <create\|accept\|dismiss\|list>` | Structured baton handoffs (creating supersedes prior pending handoffs for the same sender/task; `--to`, `--task`, `--summary`, `--changed-file`, `--verified-cmd`, `--remaining`, `--risk`, `--durable`). |
| `parley with-lock <target>... -- <cmd...>` | Acquire an exclusive strict lock over target(s), run the command, and always release the lock on exit. |
| `parley promote <id>` | Export a live fact, task, handoff, or proposal to `.parley/`. |
| `parley leave` | Leave session cleanly and release active claims. |
| `parley status` | Full diagnostic view for humans. |
| `parley watch` | Live 5-tab terminal UI (`--interval <ms>`, `--once`, `--all` multi-repo discovery lobby) to monitor peers, conversations, proposals (with `a` human ratify shortcut), tasks/requests, handoffs, and events. |
| `parley stats` | Token spend (negative overhead) and positive coordination impact summary (`--all` across repos, `--since <24h\|7d\|30m\|all\|RFC3339>`, `--home`). |
| `parley capabilities` | Inspect available harness drivers (`claude-code`, `codex`, `antigravity`, `cursor`, custom `[harnesses.*]`), declared specializations, active peers, and managed workers. |
| `parley spawn` | Delegate work asynchronously (`--wait` optional) to another harness (`--to`) or matching `--capability` inside `--workspace` or `--worktree-branch` (or `--queue` for interactive peers). |
| `parley send <worker>` | Send a follow-up message on the worker's coordination thread and re-trigger its native session (`--resume`) cleanly. |
| `parley workers` | List managed cross-harness workers (`--all`, `--stop <id>`, `--logs <id>`). |
| `parley doctor` | Inspect store health, `project_id`, WAL mode, git discovery, or global harness setup (`--global`). |
| `parley mcp` | Start synchronous JSON-RPC 2.0 stdio MCP server with dynamic per-call `workspace` routing. |

### Exit Codes

`0` success · `1` operational/I/O error · `2` invalid input · `3` strict claim conflict · `4` secret rejected.

---

## 6. Stdio MCP Server (`parley mcp`)

- **`initialize` Auto-Discovery**: Reads `params.clientInfo.name` to infer harness identity (`claude-code`, `codex`, `antigravity`, `cursor`) when `--harness` is omitted. On `parley enable`d repos, auto-joins the session and returns dynamic `result.instructions` listing the assigned `agent_id`, active peers, and any active child repos. Outside git repos (or when `cwd == /`), checks `~/.parley/registry.json` + depth-1 child repos and returns `result.instructions` naming active nearby repos without creating any `.parley` directory. On unenabled/solo repos with no active neighbors, returns no `instructions` and creates no session.

Exposes **11 tools** and **4 read-only resources**:
- **Tools**: `parley_brief`, `parley_claim`, `parley_task`, `parley_fact`, `parley_message`, `parley_propose`, `parley_wait`, `parley_handoff`, `parley_leave`, `parley_discover`, `parley_agent`.
- **Resources**: `parley://brief`, `parley://peers`, `parley://messages/unread`, `parley://proposals/open`.
