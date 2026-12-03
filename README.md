<p align="center">
  <img src="assets/parley-logo.png" alt="parley logo" width="140" height="140" />
</p>

# `parley`

A local-first, harness-agnostic coordination layer that lets independent AI coding agents—across **Claude Code**, **Codex**, **Antigravity**, **Cursor**, **Gemini CLI**, and shell workflows—align, negotiate, and share live situational awareness against the same repository without a shared parent orchestrator.

---

## The Problem

When multiple independent agents work on the same codebase across different harnesses, models, or git worktrees, every new session starts blind:

- Each agent burns tokens re-exploring the repository tree and `git log` to guess what changed and why.
- Agents accidentally edit shared hotspots or run heavy test/build gates concurrently without knowing another peer is active.
- "Thin" shared `handoff.md` files grow to tens of thousands of tokens, while critical live safety rules get buried.
- Findings, cross-lane change requests, and architectural disagreements vanish or silently overwrite each other across sessions.

`parley` gives independent harnesses a shared deterministic coordination plane—accessible uniformly over the **`parley` CLI** and **stdio MCP**.

---

## High-Level Architecture

```text
  ┌─────────────┐   ┌─────────────┐   ┌─────────────┐   ┌─────────────┐
  │ Claude Code │   │  Codex CLI  │   │ Antigravity │   │ Any Harness │
  └──────┬──────┘   └──────┬──────┘   └──────┬──────┘   └──────┬──────┘
         │ MCP / Hooks     │ MCP / CLI       │ MCP / Skill     │ CLI
         └─────────────────┴────────┬────────┴─────────────────┘
                                    ▼
                    ┌───────────────────────────────┐
                    │         parley Core           │
                    │  (CLI `parley` + stdio MCP)   │
                    │                               │
                    │  • Lease, Lane & Resource Mgr │
                    │  • 6-Tier Bounded Brief       │
                    │  • Proposals & Threaded Wait  │
                    │  • Git Reality Reconciler     │
                    └───────────────┬───────────────┘
                                    │
             ┌──────────────────────┴──────────────────────┐
             ▼                                             ▼
┌──────────────────────────────┐            ┌──────────────────────────────┐
│     Live Local Store         │  promote   │   Durable Git-Tracked Tier   │
│  (Untracked, Worktree-Shared)│ ─────────▶ │   (Opt-in, Merge-Conflict    │
│                              │            │    Free One-File-Per-Record) │
│  $(git-common-dir)/          │ ◀───────── │                              │
│    parley/state.db           │   ingest   │  <repo-root>/.parley/        │
└──────────────────────────────┘            └──────────────────────────────┘
```

### Core Design Choices

1. **Local-first, zero-daemon, zero-LLM**: Deterministic Rust binary (`<5ms` hook latency), no background daemon, no network/API keys required.
2. **Hybrid storage**:
   - **Live local tier** (`$(git rev-parse --git-common-dir)/parley/state.db`): Automatically shared across all local git worktrees without dirtying `git status`.
   - **Opt-in durable tier** (`<repo-root>/.parley/`): One YAML-frontmatter Markdown file per decision, task, handoff, or proposal for clean git merges and cross-machine / cloud-agent handoffs.
3. **Seven clean primitives**: `Session`, `Claim` (paths, `lane:<slug>`, `resource:<slug>`), `Task` (tasks & cross-lane `request`s), `Fact` (keyed, supersedable, optionally `pinned` to Tier 1), `Message` (targeted & threaded), `Proposal` (multi-round consensus with `needs_human` escalation), and `Handoff`.
4. **Token discipline with scoped doc pointers**: `parley brief` stays bounded (~900 tokens) while surfacing scope-matching `[[docs]]` pointers (`path#section` + 1-line summary) so agents read deeper references only when relevant.
5. **Five-layer zero-prompt discovery**: `parley setup` installs global always-on 4-line micro-rules and silent-when-solo lifecycle hooks (`parley hook`); `parley enable` marks a repo for automatic MCP `initialize` registration + `instructions`; and `~/.parley/registry.json` (`parley discover`, `parley_discover`, `parley watch --all`) lets parent/orchestrator sessions spot active child repos without dirtying solo repositories.

---

## Build & Install

```bash
cargo build --release
# Install binary to ~/.local/bin/parley and wire Antigravity, Codex, Claude Code, and Cursor:
./target/release/parley setup

# Verify global harness wiring:
parley doctor --global
```

### Quickstart

```bash
# Optional per-repo durable config, hooks, and AGENTS.md snippet:
parley init --durable --hooks --skill

# Opt the repo in (init does this too): MCP clients auto-join on startup in every worktree
parley enable          # `parley disable` opts out without removing files or state

# Check project store & canonical project_id
parley doctor

# Agent session lifecycle
parley brief --harness codex
parley claim src/auth/** resource:full-gate --intent "Implement refresh token rotation"
parley with-lock resource:test-suite -- cargo test
parley fact auth.ttl "Access tokens expire in 15m" --scope src/auth/** --pinned --durable
parley propose create --key auth.alg --title "Use EdDSA" --body "Switch JWT signing to Ed25519"
parley wait --watch-glob src/auth/** --on-handoff --timeout 30
parley handoff create --summary "Rotation complete" --verified-cmd "cargo test" --durable
parley leave

# Cross-harness delegation, specialization routing & persistent multi-turn threads
parley capabilities
parley spawn --to codex --workspace ../other-repo "Add integration tests for API client"
parley spawn --capability debugging --worktree-branch fix/race "Investigate flaky test"
parley send codex-w-a1b2 --wait "Now run cargo test --offline and report"
parley workers

# Live human monitoring TUI (single repo, multi-repo lobby, and one-shot snapshot)
parley watch
parley watch --all
parley watch --once --format json
parley discover ~/code

# Token spend & coordination impact telemetry
parley stats --since 24h
parley stats --all
```

---

## Specification Index

| Document | Scope |
|---|---|
| [Architecture Specification](docs/ARCHITECTURE.md) | Failure modes, hybrid storage model, primitives, lanes & virtual resources, lease TTLs, consensus escalation, git reality reconciliation, brief budgeting, and security. |
| [Protocol & Schema Specification](docs/PROTOCOL.md) | Identifiers, canonical JSON schemas, SQLite schema, durable Markdown formats, `parley` CLI contract, stdio MCP server tools/resources, and end-to-end trace. |
| [Harness Integration Guide](docs/HARNESS_INTEGRATION.md) | Agent identity across compaction, integration setups for Claude Code / Codex / Antigravity / generic harnesses, `parley init` bootstrapper, git hooks, and prompt guardrails. |
| [Open Questions](docs/OPEN_QUESTIONS.md) | Design decisions and remaining Phase 2 trade-offs. |
