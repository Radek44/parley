---
name: parley
description: Coordinate work across independent agents (Claude Code, Codex, Antigravity) using shared claims, pinned invariants, proposals, threaded messages, and handoffs.
---

# `parley` Coordination Workflow

1. **Session Start / Post-Compaction**: Call `parley_brief` (or run `parley brief --format md`) before scanning files or making edits. Pass `model` when known, and pass `parent_agent_id` for delegated sub-agents so workers nest cleanly and don't skew lead quorum.
2. **Before Editing or Exclusive Runs**: Acquire a claim with `parley_claim` (supports repo globs, `lane:<slug>`, and `resource:<slug>`). Respect active exclusive conflicts and `lane_warnings`.
   - **Scoped Command Locks**: Prefer `parley with-lock resource:<gate> -- <cmd...>` when wrapping test gates or shared commands so locks release automatically on exit.
   - **Shared Worktree Commits**: When sharing one working tree with peers, acquire `parley_claim` on `resource:git-commit` (or use `parley with-lock`) before staging/committing, stage only your lane's files (`git add <your-lane-files>`), and include any durable `.parley/` changes you promoted so the tree stays clean.
3. **Share Truths, Requests & Consensus**:
   - Record verified facts or live safety invariants (`pinned: true`) via `parley_fact`.
   - File cross-lane change requests via `parley_task` (`kind: "request"`, `scope`, `repro_cmd`).
   - Use `parley_message` (`thread_id`) + `parley_wait` (also supports `watch_globs` for claim releases and `on_handoff: true`), or `parley_propose` when peers disagree. Check any `inbox_hint` returned on tool responses with `parley_brief(mode: "delta")`.
4. **Wrap-Up / Handoff**: Emit a structured handoff (`parley_handoff`, using `durable: true` only when promoting long-lived cross-branch/cloud handoffs) and finish with `parley_leave`.
