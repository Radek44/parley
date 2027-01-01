# `parley` reference

Commands, settings, file formats, database tables and MCP tools. For an introduction, start with the [README](../README.md).

1. [Ids, times and targets](#1-ids-times-and-targets)
2. [JSON formats](#2-json-formats)
3. [SQLite schema](#3-sqlite-schema-statedb)
4. [Settings and durable files](#4-settings-and-durable-files)
5. [Commands](#5-commands)
6. [MCP server](#6-mcp-server-parley-mcp)

---

## 1. Ids, times and targets

- **Record IDs**: Crockford Base32 **ULIDs** (`01JF9X3M8Q7V4K2P9Z8N6R1W0T`).
- **Agent IDs**: What `--agent` or `PARLEY_AGENT_ID` says, otherwise a name that parley picks and remembers, such as `codex-my-repo-f90e`. [HARNESS_INTEGRATION.md §1](HARNESS_INTEGRATION.md#1-agent-identity--session-continuity) has the full rule.
- **Timestamps**: RFC 3339 / ISO-8601 UTC (`2026-12-02T08:00:00Z`).
- **Claim Targets**:
  - Repo-relative POSIX paths/globs (`src/auth/**`, `src/auth/jwt.ts`) — `..` traversal rejected.
  - Named lanes (`lane:<slug>`) — expanded using `[lanes]` in `.parley/config.toml`.
  - Virtual resources (`resource:<slug>`) — exact-match exclusive/shared locks (e.g., `resource:full-gate`).
  - Actions (`action:<name>`), for something only one agent should do, such as `action:deploy`. The name has no further colon.
- **Recipients**: `@agent` for one agent, `#topic` for a topic, `#all` for everyone. All agents can read all messages; a direct message is only listed first for its recipient.

---

## 2. JSON formats

Examples of the main records. `--format json` prints the same fields.

### 2.1 `Task` (`kind`: `"task"` | `"request"`)

```json
{
  "id": "REQ-RATE-01",
  "kind": "request",
  "title": "Return 429 when a client sends too many requests",
  "status": "open",
  "owner": "ben",
  "scope": ["src/api/**"],
  "repro_cmd": "cargo test rate_limit",
  "depends_on": [],
  "acceptance": "The 101st request in a minute gets status 429",
  "doc_refs": ["docs/API.md#Limits"],
  "durable": true,
  "updated_at": "2026-12-02T08:00:00Z",
  "updated_by": "codex-shop-a1b2"
}
```

### 2.2 `Fact` (supports `pinned: true` and `doc_refs[]`)

```json
{
  "id": "01JF9X5A1B2C3D4E5F6G7H8J9K",
  "key": "db.migrations",
  "statement": "Never edit a migration that is already on main; add a new one.",
  "scope": [],
  "evidence": null,
  "doc_refs": ["docs/DEV.md#Database"],
  "pinned": true,
  "author": "ann",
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
  "from": "codex-shop-f90e",
  "to": ["@ann", "#auth"],
  "kind": "question",
  "body": "Keep refresh tokens in the database or in Redis?",
  "refs": ["src/auth/tokens.rs"],
  "thread_id": "prop-01jf9x8a",
  "reply_to": null,
  "created_at": "2026-12-02T08:01:00Z"
}
```

### 2.4 `Proposal`

```json
{
  "id": "01JF9X8A1B2C3D4E5F6G7H8J9K",
  "key": "auth.refresh_store",
  "title": "Keep refresh tokens in the database",
  "body": "Store them in the table refresh_tokens, so that revoking works without a second service.",
  "author": "codex-shop-f90e",
  "thread_id": "prop-01jf9x8a1b",
  "scope": ["src/auth/**", "migrations/**"],
  "doc_refs": ["docs/AUTH.md#Tokens"],
  "votes": [
    { "agent_id": "codex-shop-f90e", "stance": "agree", "note": "author", "ts": "2026-12-02T08:01:00Z" }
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

Includes `agent_id`, `mode`, `cursor`, `next_cursor`, `estimated_tokens`, `truncated`, `omitted`, `conflicts`, `pinned_facts`, `pinned_unchanged`, `open_proposals`, `peers`, `unread_messages`, `pending_handoffs`, `incoming_requests`, `tasks`, `facts`, `relevant_docs`, and `reality_warnings` (kinds: `unclaimed_dirty`, `foreign_dirty`, `stale_evidence`, `branch_changed`, `shared_worktree`, `claim_expired`, `peer_claim_expired`, `orphan_handoffs`, `stale_cursor`, `config_warning`, `parley_upgraded`).

Live enablement uses marker files `<store_dir>/enabled` or `<store_dir>/disabled`, and branch transitions emit `session.branch_changed` events.

#### Delta briefs

Delta briefs (`mode: "delta"` after the first brief of a session) carry what changed:

- Pinned invariants are listed only when the pinned set differs from what the session was last shown; otherwise `pinned_unchanged` holds their count and the text says they are still in force. A newly pinned fact is a change, so such a brief is never `no_change`.
- `facts` lists the unpinned facts that other agents recorded or replaced since this agent's last brief, each once, oldest first ("New Facts" in the text). Facts read from `.parley/decisions/` count from when parley read them. They come after messages and requests. One that doesn't fit is counted under `omitted` and comes with the next delta brief, also when a full brief had no room for it. Only the first brief of an agent just counts them. A delta brief without a message carries at least one waiting fact, and a text over 400 characters is cut; `parley status` shows all of it. A brief with a new fact is never `no_change`, and one with `--no-ack` uses up nothing.
- The `shared_worktree` warning is shown once per session and again when the set of sharers changes.
- Broadcast `request` messages (a proposal waiting for votes, an ask to everyone) travel with the direct messages.
- Direct messages are placed first and have their own allowance of `delta_max_tokens`, so fixed sections cannot push one to the next call.

In every brief an item appears once:

- An unread question or request that is still open is listed under unread messages with `awaits_reply: true`, not a second time under open questions.
- The message that announces a proposal is folded into the proposal entry whenever the brief lists proposals, and it stops counting as an open question once the caller has voted or the proposal has closed.
- The `human` session of `parley watch` is not counted as a session sharing the worktree.
- A release request is carried by its own section while it is pending; the message that announced it is not repeated and asks nothing once the request is accepted, declined or expired.
- A path the caller carved out of its own claim (`--accept-release`, `--release-part`) is not reported as a conflict when a peer then claims it.

## 3. SQLite schema (`state.db`)

The database is parley's own and can change between versions; use the commands or MCP to read it. This is a summary of the main tables and columns:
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
- `hook_marks(agent_id, surface, shown_seq, fingerprint, updated_at)` — what a harness hook already showed an agent; never advances `cursors`
- `durable_ingest(rel_path, sha256, ingested_at)`
- `telemetry(id, ts, agent_id, harness, surface, op, request_tokens, response_tokens, unbounded_tokens, saved_tokens_exact, outcome, signals_json)`
- For tasks, claims and actions: `task_notes`, `claim_release_requests`, `resource_queues`, `actions`, `holds`
- For reading and bookkeeping: `message_reads`, `message_acks`, `ingested_files`, `mcp_servers`

---

## 4. Settings and durable files

### 4.1 `.parley/config.toml` (the repository's settings)

Every key is optional, and these are the defaults, except for the examples under `[lanes]`, `[protected]` and `[[docs]]`. A key or value that parley doesn't know has no effect. Commands and the first brief of a session name it in a warning: with `enforcement = "stirct"`, `advisory` applies.

```toml
[leases]
session_ttl_seconds = 1200
claim_ttl_seconds = 1200
stale_grace_seconds = 600
handoff_ttl_seconds = 86400          # A handoff nobody accepts expires after a day
external_expiry_advisory_hours = 24  # How long to mention an expired `--held-by` claim (0 = never)

[brief]
default_max_tokens = 900
delta_max_tokens = 300
git_cache_ttl_seconds = 5
initial_broadcast_limit = 3   # Older messages to everyone in an agent's first brief (0 = none)
initial_broadcast_hours = 24  # How old they may be (0 = any age)

[claims]
enforcement = "advisory"   # or "strict": refuse overlapping claims

[proposals]
default_max_rounds = 3

[lanes]
billing = ["src/billing/**", "tests/billing/**"]

[protected]
globs = ["Cargo.toml", "migrations/**"]
note = "Ask the others before you edit"

[[docs]]
path = "docs/DEV.md"
section = "Test suites"
summary = "Full gate stages, --quick flags, and timing budgets"
scope = []

[hooks]
stop_continue = true   # Stop hook hands unread direct items to the agent once; false = note for the human only

[telemetry]
tokens_per_conflict = 2500
tokens_per_handoff = 1500
tokens_per_fact = 600
tokens_per_message = 400
tokens_per_reality_warning = 800
tokens_per_proposal = 1200

# A repository can only make the secret scan stricter than your own setting (see 4.2)
[security]
scan_secrets = true
secret_action = "reject"   # "reject", "redact" or "warn"
```

`project_id = "name"` at the top of the file sets the project's name; without it parley derives one from the address of the git remote. `init --durable` also writes `[storage]`. Files from earlier versions may contain `schema_version` and `[sync]`; both have no effect and can be deleted.

### 4.2 `~/.parley/config.toml` (your own settings)

Some settings reach beyond one repository, so parley reads them only from this file. It is optional, and you create it yourself:

```toml
# Secret scan for every repository. The stricter of this and the repository's own
# [security] applies, so to loosen the scan, change or remove it there as well.
[security]
scan_secrets = true
secret_action = "redact"

# Clones that share one live store: path of the clone -> store name.
# A clone's linked worktrees count as the clone.
[shared_stores]
"~/code/my-project" = "my-project"
"~/code/my-project-2" = "my-project"

# Cross-project counted resource pools (separate WAL store; fail closed on mismatch/unavailability).
# Relative store paths start at ~/.parley/.
[shared_resources."resource:shared-gpu"]
store = "~/.local/share/parley/pools/shared-gpu.sqlite"
capacity = 1
```

`[storage] mode = "shared"` and `[shared_resources]` in a repository's `.parley/config.toml` are ignored, and so is a `[security]` section looser than yours. parley prints a warning that says what to set here instead. A repository's `.parley/config.toml` that is a link is ignored too, with a warning. In the other direction, settings such as `[claims]` or `[lanes]` only work in a repository; in your own file they give a warning too.

### 4.3 Durable records

Durable records are written as one YAML-frontmatter Markdown file per record under:
- `.parley/decisions/<slug>.md`
- `.parley/tasks/<slug>.md`
- `.parley/proposals/<ulid>.md`
- `.parley/handoffs/<ulid>.md`

`<slug>` is the key or id in lower case with other characters turned into `-`.

### 4.4 Environment variables

| Variable | Meaning |
|---|---|
| `PARLEY_AGENT_ID` | Name of the agent, like `--agent` |
| `PARLEY_HARNESS` | Program the agent runs in, like `--harness` |
| `PARLEY_DIR` | Folder of the live store, like `--store` |
| `PARLEY_PROJECT` | Name of the project |
| `PARLEY_HOME` | Home folder to use for `~/.parley` |
| `PARLEY_MCP_TOKEN` | Token for `parley mcp --http` |
| `PARLEY_MCP_WAIT_CAP_SECS` | Longest single wait of `parley_wait` over MCP (default 50) |
| `PARLEY_GH_BIN` | Program that `parley task sync --github` starts instead of `gh` |
| `PARLEY_FORCE=1` | Skips the git pre-commit check for one commit |

parley also reads `CLAUDECODE`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SESSION_ID` and `CLAUDE_PID`, which Claude Code sets.

---

## 5. Commands

This table is a summary. `parley <command> --help` lists every option.

Global flags: `--format md|json`, `--agent <id>`, `--store <path>`, `--harness <name>`.

| Command | Purpose & Key Flags |
|---|---|
| `parley setup` | Global one-command installer into Antigravity, Codex, Claude Code, and Cursor (`--claude`, `--codex`, `--antigravity`, `--cursor`, `--no-global-rules`, `--no-global-hooks`, `--dry-run`, `--uninstall`). |
| `parley init` | Bootstrap per-repo store, `AGENTS.md`/`CLAUDE.md`, `.mcp.json`, `--durable`, `--hooks`, `--skill`, `--dry-run`, `--uninstall`, `--purge`. |
| `parley enable` / `disable` | Switch parley on or off for this clone and its worktrees (`<store_dir>/enabled\|disabled`). `disable` keeps all data; hooks are silent and MCP clients don't join by themselves. |
| `parley whoami` | Print the name parley uses for you here (`--export` prints shell variables). |
| `parley discover` | Discover Parley-coordinated repositories near a path and across `~/.parley/registry.json` (`--all`, `--home`) without initializing new stores. |
| `parley hook` | Silent-when-solo harness lifecycle hooks (`session-start`, `pre-edit [--file <p>] [--block]`, `pre-tool`, `stop`, `notification`, `session-end`), and the check for `git commit` (`pre-commit`, exit code `3` when strict mode stops the commit). Exits `0` silently on solo repos. Given a Claude Code payload on stdin, `pre-edit`, `pre-tool` and `stop` reply in Claude Code's JSON hook format so the text reaches the model (see [HARNESS_INTEGRATION.md §3.1](HARNESS_INTEGRATION.md)). |
| `parley brief` | Join/renew session and print 6-tier bounded brief (`--mode full\|delta`, `--since-seq`, `--max-tokens`, `--scope`, `--model`, `--task`, `--summary`, `--ack`/`--no-ack`). |
| `parley join` | Explicit session join/heartbeat (`--observer`, `--replaces`). |
| `parley pause` | Say that you are away for a while. Claims stay. |
| `parley claim <target>...` | Claim files, `lane:<slug>`, `resource:<slug>` or `action:<name>` (`--mode`, `--intent`, `--ttl`, `--strict`, `--force --reason`, `--check-only`, `--list`, `--mine`). By default an overlapping claim is granted, with a warning and exit code `0`, also with `--check-only`; add `--strict` when a script has to stop. `--request-release`, `--accept-release`, `--decline-release` and `--release-part` hand over part of a claim. `--capacity <n>` makes a resource available `n` times; when all places are taken the claim is queued and ends with `5`. |
| `parley release [<target>...\|--all]` | Give up files, lanes, resources or claim ids. Afterwards you hold nothing of the target: a claim that it covers ends, and a wider claim stays without that part. Claiming the wider target again takes the part back, unless someone else has it. |
| `parley task <add\|update\|list\|note\|upsert\|sync>` | Manage tasks and cross-lane requests (`--kind task\|request`, `--scope`, `--repro-cmd`, `--doc-ref`, `--durable`). `upsert --file` reads JSON lines: a line with an invalid value is counted as failed, the others are saved. `sync --github` updates tasks that have a pull request URL through `gh`. |
| `parley board` | Tasks by status (`--mine`, `--owner`, `--since`, `--all`, `--out <file>`). |
| `parley fact <key> <statement>` | Record/supersede fact, or several with `--file` (`--scope`, `--pinned`, `--doc-ref`, `--evidence-cmd`, `--commit`, `--passed`, `--durable`). |
| `parley msg <body...>` | Send targeted/threaded message (`--to`, `--kind`, `--ref`, `--thread`, `--reply-to`, `--answers`, `--corrects`, `--retracts`). Without `--to` it goes to the agents named at the start of the text (`@bob, @carol: …`), otherwise to the author of the message it answers, otherwise to everyone. An unknown name is refused; `--to "#all"` sends to everyone regardless of the text. |
| `parley ack <seq>...` | Mark questions or requests as dealt with. |
| `parley propose <create\|vote\|list>` | Open proposal (`--key`, `--title`, `--body`, `--max-rounds`, `--durable`) or vote (`--stance agree\|counter\|object`, `--note`, `--escalate`, `--ratify`). A proposal stays open until someone ratifies it. For an agent, `--ratify` needs the agreement of an agent other than the author and no open `counter` or `object` vote, and it is refused with exit code `2` after an escalation. A refused vote saves nothing. `--agent human` can always ratify. |
| `parley wait` | Block up to `--timeout` seconds (default 30, exit code `0` also when nothing came) for thread/direct messages, proposal updates, `--watch-glob` claim releases, or `--on-handoff` arrivals. |
| `parley handoff <create\|amend\|accept\|dismiss\|list>` | Structured baton handoffs (creating supersedes prior pending handoffs for the same sender/task; `--to`, `--task`, `--summary`, `--changed-file`, `--verified-cmd`, `--verified-exit`, `--remaining`, `--risk`, `--durable`). Without `--verified-exit` the exit code is stored as `null`, meaning not reported. With several `--verified-cmd`, one `--verified-exit` counts for all of them. `accept` prints the content. A handoff addressed to another agent needs `--force --reason "<why>"` (MCP: `force`, `reason`); the sender and the addressee get a message. |
| `parley with-lock <target>... -- <cmd...>` | Acquire an exclusive strict lock over target(s), run the command, and release the lock when it ends. Claims you held before stay. Refused at once with exit code `3` when someone else holds the target; otherwise it ends with the command's own exit code. The command line is recorded and shown to the others, without what looks like a key, unless you give `--intent`. |
| `parley act <kind> <target>` | Note something done outside the repository, such as `parley act pr-merge pr:42` (`--planned`, `--sha`, `--note`, `--list`). |
| `parley hold <target>` | Ask everyone not to act on a lane, task or pull request (`--reason`, `--until`, `--release`, `--list`). `parley act` then refuses, unless `--override-hold` is given. |
| `parley promote <id>` | Export a live fact, task, handoff, or proposal to `.parley/`. |
| `parley leave` | Leave session cleanly and release active claims (`--keep-claims`, `--final`; `--task`, `--status` and `--note` update a task on the way). |
| `parley status` | Everything in the store, for humans. The output can contain private paths and messages. |
| `parley log` | List events, without their text and without joining (`--since`, `--limit`, `--type`). |
| `parley watch` | Live dashboard (`--interval <ms>`, `--once`, `--all` for all projects) with seven tabs: `1` Overview, `2` Board, `3` Actions, `4` Chat, `5` Proposals, `6` Activity, `7` Holds/Pools. Keys: `/` filter, `m` message, `n` note on a task (tab 2), `a` ratify (tab 5), `A` accept and `d` dismiss a handoff (tab 6), `x` clear a hold (tab 7), `q` quit. `a`, `A`, `d` and `x` ask first; `y` confirms, any other key cancels. |
| `parley stats` | Tokens parley used, and an estimate of avoided rework that is not measured (`--all` across repos, `--since <24h\|7d\|30m\|all\|RFC3339>`, `--home`). |
| `parley doctor` | Shows the state of the store, `project_id`, whether parley is on and why, the claim mode, the Claude Code hooks (yours and the repository's), and the git check. `--global` shows what `parley setup` installed. When the store can't be written to, it reports `ok: false` with the reason in `store_error` and exits `1`. `unused_store_dir` names a leftover `.parley/local` store in a git repository. |
| `parley upgrade` | List sessions that run an older build (`--notify` sends them a message). It doesn't download anything. |
| `parley ingest <dir>` | Turn text files that an agent without parley drops in a folder into messages (`--watch`, `--to`, `--sender`). |
| `parley mcp` | Start the MCP server on stdin and stdout, or with `--http <addr>` over HTTP. Each tool call can name another `workspace`. |

### Exit Codes

`0` success · `1` operational/I/O error · `2` invalid input · `3` strict claim conflict · `4` secret rejected · `5` queued, not claimed yet.

With `--format json` errors are printed to stdout, otherwise to stderr. Exit code `5` isn't an error: a `resource:` claim on a full pool prints its normal answer, with `queued` and `queue_position` instead of `claim`. Claim again when parley tells you that a place is held for you. `git commit` ends with `1` when the pre-commit check refuses, because git doesn't pass on the hook's code.

---

## 6. MCP server (`parley mcp`)

- **`initialize` Auto-Discovery**: Reads `params.clientInfo.name` to infer harness identity (`claude-code`, `codex`, `antigravity`, `cursor`) when `--harness` is omitted. On `parley enable`d repos, auto-joins the session and returns dynamic `result.instructions` listing the assigned `agent_id`, active peers, and any active child repos. Outside git repos (or when `cwd == /`), checks `~/.parley/registry.json` + depth-1 child repos and returns `result.instructions` naming active nearby repos without creating any `.parley` directory. On unenabled/solo repos with no active neighbors, returns no `instructions` and creates no session.

Exposes **13 tools** and **4 read-only resources**:
- **Tools**: `parley_brief`, `parley_claim`, `parley_task`, `parley_fact`, `parley_message`, `parley_propose`, `parley_wait`, `parley_handoff`, `parley_board`, `parley_act`, `parley_hold`, `parley_leave`, `parley_discover`.
- **Resources**: `parley://brief`, `parley://peers`, `parley://messages/unread`, `parley://proposals/open`.

### 6.1 Tool Result Format

A `tools/call` result carries exactly one text block (`result.content[0].text`) and no `structuredContent`. Results stay in the calling agent's context for the rest of its session, so the default is written for a reader:

| Mode | Selected by | `content[0].text` |
|---|---|---|
| **Text** (default) | nothing, or `format: "text"` on the call | `parley_brief` and `parley_board` return the same Markdown as the CLI. Mutations return a one-line acknowledgement (`ok claim <id> [exclusive] src/auth/jwt.rs — lease 20m (to 22:43Z)`), followed by `conflict:`, `warn:` and `lane:` lines when present. Lists return one line per item. Trailing `inbox:` and `upgrade:` lines carry the inbox hint and upgrade warning. |
| **JSON** | `format: "json"` on the call, or a server started as `parley --format json mcp` | The full result object as compact (single-line) JSON. |

- Acknowledgements omit fields the caller just sent. Identifiers the caller needs later (claim, handoff, proposal and fact IDs, message and note `seq`) are always present.
- Accepting or dismissing a handoff prints its summary, remaining work, risks, changed files and verified commands; creating or amending one does not echo them.
- A batch acknowledgement lists each written item's ID by input index (`ids: [0] T-1, [2] 01J…`) and one `fail` line per rejected item.
- Delivered messages carry the same `(corrects #n)`, `(retracts #n)`, `[corrected by #n]` and `[retracted by #n]` tags as the brief.
- A claim acknowledgement prints at most three `lane:` warnings and a count of the rest. JSON mode returns all of them.
- Result keys without a dedicated text rendering are printed as `key: value` lines, so no field is dropped silently.
- Errors set `isError: true`. Text mode returns `error: <message>` plus one `conflict:` line per strict conflict; JSON mode returns `{"error", "exit_code", "conflicts"?}`.
- `format` is accepted on every tool and is deliberately left out of the tool schemas to keep `tools/list` small.
- Parameters that a tool doesn't have are named in a `note:` line, in JSON mode in `call_notes`. The call goes on without them.
- Every tool that stores text takes `allow_secret_like`. With `secret_action = "warn"`, a `note:` line says which text looks like a key.
- `parley_task` accepts `add` and `update` as aliases of `upsert`.
- Guessed parameter names are accepted, because harnesses that load schemas on demand let a model call a tool before it has seen the schema: `parley_claim` takes `paths`, `path`, `files`, `file`, `glob` or `patterns` for `globs`; `parley_message` takes `message`, `text` or `content` for `body` and maps the kinds `answer`, `reply`, `response`, `note`, `status` and `update` to `info`; `parley_fact` takes `evidence` as a plain string (a commit hash becomes `kind: "commit"`, anything else `kind: "inspection"` plus a `doc_refs` entry).
- Every list parameter also accepts a single string or a JSON array serialized into a string.
- `parley_message` without `to` picks its recipients like `parley msg` does.
- `parley_handoff` takes `verified` as a list of commands, each as text or as `{"command", "exit_code"?, "commit"?}`. A missing `exit_code` is stored as `null` (not reported). Anything it cannot read, unknown fields included, is refused instead of dropped.
- Messages that do not fit into a brief stay unread: the read position stops before the first one, and the next brief continues there. Messages to everyone arrive oldest first.
- `parley_claim` with `action: "release"` needs `globs` or `claim_id`; `release_all` releases everything. With `claim_id` it releases that one claim of the caller; its other claims stay, including ones that overlap it. The answer lists ended claims in `released_ids`, and claims that go on without the released part in `partly_released`.
- A proposal waiting for the caller's vote is never omitted from a brief for budget.
- `parley_message` with `answers` or `reply_to` naming a task id records the id in `refs` instead of failing.
- Looking at existing claims and saving the new one is one locked step. When several agents ask at the same moment, one gets the claim without a conflict and each of the others sees it (or is refused under `--strict`); claims with `--capacity` never get more seats than that. The others are queued. A free place is held for the first of them for 5 minutes, then for the next (over MCP, `queued` is a normal answer and not an error).
- A claim granted over a live exclusive claim answers `CONTESTED claim …` instead of `ok claim …`, and the first owner receives one direct `warning` message that names the new claim's paths and the owner's claim they overlap. Renewals do not repeat it.
- A proposal the caller has not voted on carries its text (`body`, up to 600 characters) in the brief.
- The inbox hint names open requests (`1 open request(s) for you: R-1`) and open proposals awaiting the caller's vote, and gives the matching next step.
- `parley_wait` blocks for at most 50 seconds per call, because MCP clients abort a tool call at about 60 seconds. When the requested `timeout_seconds` is longer and nothing arrived, the result carries `wait_again_seconds` and the text says to call `parley_wait` again. `PARLEY_MCP_WAIT_CAP_SECS` changes the cap. The CLI `parley wait` is not capped.
- A refused strict claim names what the caller can do next: message the owner, `request_release`, or `force`.
- `parley_leave` adds `unread_at_leave` (text: `note: you left without reading: …`) when messages, votes or requests for the caller are still unread. After a leave the Stop and Notification hooks stay silent for that session until it joins again.
- When the two owners of a contested claim work in different worktrees, the warning and the claim result add that the edits will meet in a git merge and advise taking turns.
- The warning that a new claim "overlaps your ended claim" is sent for a claim that expired or was taken, not for one its owner released (`release`, `leave`, the end of `with-lock`).
- A vote accepts everyday words for the three stances: `yes`, `approve`, `accept`, `support`, `ok`, `+1` for `agree`; `disagree`, `reject`, `no`, `oppose`, `against`, `-1` for `object`; `amend`, `alternative`, `counterproposal` for `counter`. A proposal that escalates on its last round keeps `round` equal to `max_rounds`.
- `initialize.instructions` contains a one-line list of the parameters of the four most used tools.
- Resources with `mimeType: application/json` return compact JSON.

### 6.2 HTTP Transport (`parley mcp --http <addr>`)

The same tools and resources are served as JSON-RPC 2.0 over HTTP/1.1: `POST /mcp` (or `/`) for requests, `GET /health` for a liveness probe. `/health` answers without a token and shows parley's version and build. Responses are JSON only (no SSE). The `Origin` and `Host` checks run on every request before routing, including `GET /health`; the bearer check runs after routing, on `POST /mcp` and `POST /`:

| Check | Applies | Failure |
|---|---|---|
| Every `Origin` header is `http(s)://` on a loopback host (`localhost`, `127.0.0.0/8`, `[::1]`, any port). `null` is refused. | Always, with or without a token | `403 {"error":"origin not allowed"}` |
| Every `Host` header names a loopback host (port optional). A request with no `Host` passes. | Only when no `--auth-token` / `PARLEY_MCP_TOKEN` is set | `403 {"error":"host not allowed"}` |
| `Authorization: Bearer <token>` matches (constant-time). | `POST` only, when a token is set | `401 {"error":"unauthorized"}` |

- Set the token in `PARLEY_MCP_TOKEN` instead of using `--auth-token`, so that it doesn't show in the list of processes. With an empty value the server doesn't start.
- The connection isn't encrypted. Whoever has the token can act as any agent.
- Binding to a non-loopback address without a token is refused at startup.
- The `Host` check hardens a tokenless loopback server: it refuses DNS-rebinding requests and requests that a tunnel or reverse proxy forwards under its public hostname. It does not stop a proxy configured to rewrite `Host` to `localhost`, so it is not access control. Any client that is not on the same machine needs a token.
- Without a token, non-loopback names that still reach the machine (`host.docker.internal`, an `/etc/hosts` alias) are refused too. Containers and VMs that call the host need a token.
- `initialize` returns an `Mcp-Session-Id` header. Requests that omit it share one `default` session, so clients sharing a server should send their session ID, or pass `agent_id` on each call.
