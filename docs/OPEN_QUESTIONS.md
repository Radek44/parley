# `parley` Open Design Questions

Review and track remaining Phase 2 design choices.

---

## 1. Implementation Runtime & Distribution *(Resolved: Rust)*

**Decision**: Built in **Rust** (`parley` single static binary using `rusqlite` bundled SQLite, `clap`, `globset`, and synchronous JSON-RPC stdio MCP) for `<5ms` hook latency and zero runtime dependencies.

---

## 2. Default Claim Enforcement Policy

**Question**: Should file/glob/lane/resource claims default to **purely advisory** or **soft-blocked in harness hooks**?

- **Option A — Purely advisory by default** (`enforcement = "advisory"`): `parley claim` and hooks warn loudly with owner/intent details, never blocking edits unless `--strict` or `config.toml` sets `enforcement = "strict"`.
- **Option B — Soft-blocked for `exclusive` claims when hooks are installed**: Claude `PreToolUse` / `pre-commit` blocks writes to another active agent's `exclusive` claim unless `--force` / `PARLEY_FORCE=1` is used.

---

## 3. Live Store Fallback in Strict Sandboxes

**Question**: What if a sandboxed harness blocks writes to `$(git rev-parse --git-common-dir)/parley/` (outside the worktree) or blocks SQLite WAL `-shm` files?

- **Current behavior**: `parley` falls back automatically from `WAL` to `DELETE` journal mode. When `<git-common-dir>/parley` can't be written to, it stops with an error and does not open a store elsewhere: agents in different stores would not see each other's claims.
- **Phase 2 option**: Per-event atomic JSON files + materialized `snapshot.json` if strict container mounts ever disallow SQLite file locking altogether.

---

## 4. Cross-Machine & Cloud Sync Mechanism

**Question**: How should cross-machine / cloud handoffs (e.g., Codex Cloud <-> local Antigravity/Claude) synchronize by default?

- **Option A — Feature-branch commits (`.parley/`) (Current default)**: Durable `decisions/`, `tasks/`, `handoffs/`, and `proposals/` travel in the working branch/PR. Zero extra git machinery; naturally reviewable in PRs.
- **Option B — Dedicated orphan git branch (`parley-sync`) via `parley push` / `parley pull`**: Keeps coordination artifacts completely out of product PR diffs while still using Git as the transport.
- **Option C — One hub with thin clients *(direction accepted 2026-12-09)***: An optional long-lived `parley serve` on an always-on machine owns the store and is the only process that applies lease rules. The CLI, hooks, and a stdio MCP shim on other machines forward to it and report their own host, worktree, branch, and dirty files. Local-only use keeps the zero-daemon model. Sandboxes that cannot reach the hub fall back to an outbox on their work branch; managed cloud sessions can push only to their assigned branch, which rules out Option B for them. Design, prerequisites (credential-bound identity, release binaries), and sequencing: [EVOLUTION_REVIEW.md §4.F–§4.G](EVOLUTION_REVIEW.md).

---

## 5. Multi-Repository / Workspace-Group Scope

**Question**: Should `parley` stay strictly one store per Git repository (with `PARLEY_DIR` override for sibling repos), or add a first-class workspace-group manifest (`repo:relative/path` prefixes)?

---

## 6. Human Observability UX

**Question**: Beyond `parley status` and `cat .git/parley/brief.md`, what human-facing view is most valuable next?

- **Option A — CLI `parley watch` terminal dashboard**: Live split view showing peers, lane/resource locks, open proposals (`needs_human`), and message threads.
- **Option B — MCP App / IDE side-panel UI**: Rich interactive panel inside Antigravity / IDE showing live agent graph, claim overlaps, and one-click ratify/escalate/handoff actions.
