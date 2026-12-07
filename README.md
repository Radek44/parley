<p align="center">
  <img src="assets/parley-logo.png" alt="parley logo" width="140" height="140" />
</p>

# `parley`

**Local-first, harness-agnostic coordination for independent AI coding agents.**

`parley` gives agents running across **Claude Code**, **Codex**, **Antigravity**, **Cursor**, **Gemini CLI**, and shell automation a shared, deterministic coordination plane over the same repository—without a central orchestrator, daemon, cloud service, or LLM-in-the-loop middleware.

---

## Why `parley` Exists

When multiple agents or terminals work on the same codebase across harnesses, models, or `git worktree`s:

- **Blind starts waste tokens**: Every session re-reads files and `git log` to figure out what peers changed or decided.
- **Silent collisions break builds**: Two agents edit the same hotspot or run mutually exclusive build/test gates simultaneously.
- **Flat handoff files bloat**: Shared `handoff.md` files grow monotonically while urgent warnings, blocked prompts, and active claims get buried.
- **Disagreements and questions vanish**: Cross-lane requests, open questions, and architectural proposals lack structured tracking or escalation.

`parley` solves this with sub-5ms SQLite + WAL coordination shared automatically across all local git worktrees, exposed identically via the **`parley` CLI**, **stdio MCP**, and an optional **HTTP JSON-RPC MCP** server (`parley mcp --http`).

---

## How `parley` Works

### 1. System & Hybrid Storage Topology

All harnesses connect through the same `parley` core engine. Ephemeral live state stays untracked inside the repository's shared git common directory (never dirtying `git status`), while finalized decisions, tasks, proposals, and handoffs can be promoted into conflict-free one-file-per-record Markdown under `.parley/`.

```mermaid
flowchart TB
    subgraph Clients["Independent Agent Harnesses"]
        CC["Claude Code (MCP + Lifecycle Hooks)"]
        CX["Codex CLI (MCP + CLI)"]
        AG["Antigravity (MCP + Skill)"]
        RM["Remote or Sandboxed Agent (HTTP MCP)"]
        FO["File-Only Agent (parley ingest)"]
    end

    subgraph Core["parley Single Rust Binary"]
        CLI["CLI Surface (parley ...)"]
        MCP["MCP Servers (stdio JSON-RPC + HTTP POST /mcp)"]
        HOOKS["Silent-When-Solo Hooks (pre-edit, pre-tool, notification)"]
        TUI["Human Monitor & Telemetry (parley watch, stats, discover)"]
        ENG["Core Engine (Claims, Leases, Brief, Sync)"]
    end

    subgraph Storage["Hybrid Coordination Storage"]
        DB["Live Shared Store: $(git-common-dir)/parley/state.db (SQLite WAL)"]
        DUR["Durable Git-Tracked Tier: .parley/{decisions,tasks,proposals,handoffs}/*.md"]
        REG["Cross-Repo Discovery Registry: ~/.parley/registry.json"]
    end

    CC -->|"stdio MCP + hooks"| MCP
    CC --> HOOKS
    CX -->|"stdio MCP + CLI"| MCP
    CX --> CLI
    AG -->|"stdio MCP"| MCP
    RM -->|"POST /mcp + Bearer Auth"| MCP
    FO -->|"Markdown drops -> messages"| CLI

    CLI --> ENG
    MCP --> ENG
    HOOKS --> ENG
    TUI --> ENG
    ENG --> DB
    ENG -->|"touch project heartbeat"| REG

    DB -->|"parley promote / --durable"| DUR
    DUR -->|"automatic SHA-256 ingest"| DB
```

**Design invariants:**
- **Zero daemon & zero LLM calls**: Every command opens WAL-mode SQLite directly (`<5ms` hook checks), except long-lived MCP processes and optional `parley mcp --http` / `parley ingest --watch`.
- **Two complementary storage tiers**:
  - **Live store (`state.db`)**: Automatically shared across the main repo and all linked `git worktree`s via `$(git rev-parse --git-common-dir)/parley/state.db` (or `shared` mode at `~/.local/share/parley/projects/<project_id>` for sibling clones).
  - **Durable tier (`.parley/`)**: Opt-in YAML-frontmatter Markdown files committed to git so long-lived invariants, tasks, proposals, and handoffs survive fresh checkouts and remote agents.

---

### 2. Six-Tier Token-Budgeted `brief` Pipeline

`parley brief` packs high-signal state within a strict token budget (default ~900 tokens full / delta, or `--mode delta` returning a 1-line `no change since seq N` when nothing relevant changed):

```mermaid
flowchart LR
    IN["Brief Request (mode: full | delta, max_tokens, scope)"] --> CHK{"Delta mode & no changes?"}
    CHK -->|"Yes"| FAST["Fast Path: 'no change since seq N' (~10 tokens)"]
    CHK -->|"No"| T1["Tier 1: Critical Safety (Pinned Facts, Conflicts, Release Requests, Blockers, Pre-tool Intents)"]
    T1 --> T2["Tier 2: Actionable Inbox (Direct @you Messages, Proposals, Pending Handoffs, Own Tasks, Open Questions)"]
    T2 --> T3["Tier 3: Live Context (Active/Blocked/Away Peers, Claims, Exclusions, Resource Queues)"]
    T3 --> T4["Tier 4: Ambient Work (#all Broadcasts, Remaining Open Tasks, Collapsed Done Count)"]
    T4 --> T5["Tier 5: Scoped Knowledge (Relevant Facts + Scope-Matched [[docs]] Pointers)"]
    T5 --> T6["Tier 6: Reality Reconciler (Unclaimed Dirty Files, Stale Fact Evidence, Branch/Expired-Claim Warnings)"]
    T6 --> ACK["Per-message Safe Ack (Only delivered seqs advance read cursor)"]
```

- **Never drops unread messages on truncation**: Individual delivery tracking (`message_reads`) only advances a peer's cursor up to the lowest undelivered message `seq`.
- **Token-light polling**: Calling `parley brief --mode delta` repeatedly costs ~10 tokens when idle, yet always surfaces Tier 1 alerts (`blocked` peers, release requests, direct `@you` upgrade notices, conflicts).

---

### 3. Multi-Agent Coordination & Polite Claim Flow

Agents coordinate file edits, shared test/build gates, questions, and consensus without stepping on each other:

```mermaid
sequenceDiagram
    participant A as Agent A (Codex)
    participant P as Parley Store (SQLite WAL)
    participant B as Agent B (Claude Code)

    A->>P: parley brief
    A->>P: parley claim "src/auth/**" --intent "Auth refactor"
    P-->>A: Claim C1 active

    B->>P: parley brief
    B->>P: parley claim "src/auth/jwt.rs" --strict --check
    P-->>B: StrictConflict (owned by Agent A)

    B->>P: parley claim --request-release C1 --reason "Fix JWT expiry" "src/auth/jwt.rs"
    P->>A: @agent-a request + surfaces in Agent A brief

    A->>P: parley claim --accept-release REQ1
    P-->>A: Claim C1 stays active over "src/auth/**" with exclusions=["src/auth/jwt.rs"]
    P-->>B: Wakes parley wait --watch-glob "src/auth/jwt.rs"

    B->>P: parley claim "src/auth/jwt.rs"
    B->>P: parley msg @agent-a --kind question --thread auth "Keep 15m TTL?"
    A->>P: parley msg @agent-b --answers SEQ "Yes, 15m confirmed"
    B->>P: parley handoff create --to @agent-a --task T-14 --summary "Fixed JWT expiry"
    B->>P: parley leave
```

---

### 4. Session & Lease Lifecycle

Sessions and leases prevent stale locks while protecting humans/agents paused mid-turn or waiting on approval prompts:

```mermaid
stateDiagram-v2
    [*] --> active: join / brief / tool call
    active --> blocked: hook notification (permission or idle prompt)
    blocked --> active: any Parley write, brief, or pre-tool hook
    active --> away: parley pause --reason ...
    away --> active: join / brief / tool call
    active --> stale: TTL elapsed (inside grace window)
    stale --> active: session renewal or write
    stale --> expired: grace window elapsed (sweep emits claim.expired + wakes waiters)
    active --> left: parley leave (releases claims unless --held-by or --keep-claims)
    left --> active: next join or brief
```

- **Human prompts don't drop locks**: While a session is `blocked` (Claude `Notification` hook) or `away` (`parley pause`), `sweep_leases` and `list_claims` preserve its claims cleanly across TTL ticks.
- **No accidental stealing of active work**: Timed-out polite release requests (`--request-release ... --timeout 300`) auto-promote **only** if the owner has gone `stale`, `expired`, or `left`—never while `active`, `blocked`, or `away`.

---

## Core Coordination Primitives

| Primitive | What It Tracks | Key Capabilities |
|---|---|---|
| **Session** | Active/away/blocked/left agents & long-lived MCP PIDs | Worktree & branch drift detection, `observer` read-only mode, `build_id` mixed-version warnings, `mcp_servers` table |
| **Claim** | Exclusive or shared locks on globs, `lane:<slug>`, `resource:<slug>`, `action:<key>` | Partial `--force --reason` exclusions, polite `--request-release` / `--release-part` / `--accept-release`, counted `resource:<slug> --capacity N` FIFO pool queueing, `--held-by` external runner claims |
| **Task** | Work items & cross-lane `request`s | Dependency DAG + ASCII graph in `watch`, `owner_only` write guard, structured PR fields (`url`, `head`, `base`, `ci`, `review`, `reviewers`, `writer`, `observed_at`), transactional JSONL batch upsert, opt-in `task sync --github` |
| **Fact** | Keyed truths & architectural decisions | Automatic supersession by key, optional evidence (`commit`, `test`), `pinned` Tier-1 invariants, scoped `[[docs]]` pointers, JSONL batch record |
| **Message** | Targeted (`@agent`), topic (`#topic`), or broadcast (`#all`) async messages | Threads (`thread_id`), reply validation (`--reply-to`), open question/request tracking (`--answers`, `parley ack <seq>`), recipient status warnings (`away`, `blocked`, `left`, `expired`) |
| **Proposal** | Structured multi-round team consensus | Peer voting (`agree`, `counter`, `object`), auto-escalation to `needs_human` at `max_rounds`, quorum hint, auto-ratifies into keyed `Fact` |
| **Handoff** | Structured baton passes across turns/harnesses | `changed_files`, verified commands, remaining work, targeted auto-supersede preserving durable records, expiry TTL sweep |

---

## Quick Start & Zero-Prompt Discovery

### Build & Global Harness Setup

```bash
cargo build --release

# Install binary atomically to ~/.local/bin/parley (safe for macOS arm64 codesign)
# and wire Antigravity, Codex, Claude Code, and Cursor:
./target/release/parley setup

# Verify global harness wiring, micro-rules, and hooks:
parley doctor --global
```

`parley setup` + `parley enable` configure **5-layer zero-prompt discovery**:
1. Global always-on micro-rules instruct harnesses to check Parley when `.parley/` or peers exist.
2. Silent-when-solo Claude Code hooks (`SessionStart`, `PreEdit`, `PreToolUse`, `Notification`, `Stop`, `SessionEnd`) cost zero output in solo repos.
3. `parley enable` (or `parley init`) makes stdio MCP `initialize` auto-join enabled repos and inject live peer instructions.
4. `~/.parley/registry.json` (`parley discover`, `parley_discover`, `parley watch --all`) surfaces active child repos from parent workspaces without creating stores in uncoordinated folders.
5. Long-lived stdio MCP servers automatically detect binary upgrades and re-exec cleanly in place (`try_reexec_if_upgraded`), while `parley upgrade --notify` warns any live, `left`, or `expired` peers running old builds.

### Initialize a Repository

```bash
# Opt in the repository (creates .parley/, config, optional hooks and AGENTS.md snippet):
parley init --durable --hooks --skill

# Lightweight opt-in/out for MCP auto-join across all worktrees:
parley enable      # or `parley disable` without removing files or state
parley doctor
```

---

## Common Workflows

### Standard Multi-Agent Turn

```bash
parley brief --harness codex
parley claim "src/auth/**" --intent "Implement refresh token rotation"
parley with-lock resource:test-suite -- cargo test
parley fact auth.ttl "Access tokens expire in 15m" --scope "src/auth/**" --pinned --durable
parley msg @claude-rev --kind question --thread auth "Ready for security pass?"
parley handoff create --to @claude-rev --summary "Rotation complete" --verified-cmd "cargo test" --durable
parley leave
```

### Partial Force-Steal, Polite Release Requests & Counted Resource Pools

```bash
# Politely ask an active peer for a sub-path inside their directory claim:
parley claim --request-release <CLAIM_ID> --reason "Need helper fix" "src/auth/jwt.rs" --timeout 300

# Owner carves out only that path (keeps "src/auth/**" active with exclusion):
parley claim --accept-release <REQ_ID>
# Or manually:
parley claim --release-part <CLAIM_ID> "src/auth/jwt.rs"

# Force-steal against an active peer requires --reason (also carves only the overlapping sub-scope):
parley claim "src/auth/jwt.rs" --force --reason "Urgent hotfix"

# Counted resource pool (e.g. 2 GPU workers max; 3rd caller queues FIFO & gets notified when freed):
parley claim resource:gpu-worker --capacity 2 --intent "Eval shard 1"
parley wait --watch-glob resource:gpu-worker --timeout 60
```

### Tasks, Dependency Graphs, Owner-Only Guard & GitHub PR Sync

```bash
# Create tasks with dependencies, PR metadata, and owner-only write protection:
parley task add --id T-BASE --title "Core schema" --status done
parley task add --id T-PR-42 --title "Integrate endpoint" \
  --owner alice --depends-on T-BASE --owner-only \
  --url https://github.com/org/repo/pull/42 --writer codex

# Refresh head/base/CI/review/status from GitHub CLI (`gh pr view`) on tasks with PR URLs:
parley task sync --github

# Batch upsert tasks or facts transactionally from JSONL:
parley task upsert --file tasks.jsonl
parley fact upsert --file facts.jsonl
```

### Bridging File-Only, Sandboxed & Remote Agents

```bash
# Ingest Markdown/text/JSON notes dropped by file-only agents (deduped by SHA-256, auto-attributed):
parley ingest ./agent-drop --watch --interval-ms 1000

# Serve JSON-RPC 2.0 MCP over HTTP (GET /health, POST /mcp):
parley mcp --http 127.0.0.1:8787 --auth-token "$PARLEY_MCP_TOKEN"
```

### Monitoring, Upgrades & Auditing

```bash
parley watch                  # Interactive 5-tab TUI (Overview, Chat, Proposals, Tasks DAG, Activity)
parley watch --all            # Multi-repo lobby monitor
parley watch --once           # One-shot Markdown or `--format json` snapshot
parley status                 # Full diagnostic dump (sessions, claims, queues, MCP PIDs, telemetry)
parley log --since 0 --type "claim.*"   # Strictly read-only event log (never initializes or writes)
parley upgrade --notify       # Check live/left/expired peers & MCP PIDs; warn outdated @agents directly
parley stats --all --since 24h          # Token spend vs. brief compression & avoided rework telemetry
```

---

## Specification & Reference Docs

| Document | Scope |
|---|---|
| [Architecture Specification](docs/ARCHITECTURE.md) | Failure modes, hybrid storage model, primitives, lanes & virtual resources, lease TTLs, consensus escalation, git reality reconciliation, brief budgeting, and security. |
| [Protocol & Schema Specification](docs/PROTOCOL.md) | Identifiers, canonical JSON schemas, SQLite schema, durable Markdown formats, `parley` CLI contract, MCP tools/resources, and trace examples. |
| [Harness Integration Guide](docs/HARNESS_INTEGRATION.md) | Agent identity across compaction, setups for Claude Code / Codex / Antigravity / generic harnesses, hooks, git hooks, and prompt guardrails. |
| [Open Questions](docs/OPEN_QUESTIONS.md) | Design decisions and longer-horizon trade-offs. |
