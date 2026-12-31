---
name: parley
description: Coordinate work across independent agents (Claude Code, Codex, Antigravity) using shared claims, pinned invariants, proposals, threaded messages, and handoffs.
---

# `parley` Coordination Workflow

1. **Session Start / Post-Compaction**: Call `parley_brief` (or run `parley brief --format md`) before scanning files or making edits. Pass `model` when known, and pass `parent_agent_id` for delegated sub-agents so workers nest cleanly and don't skew lead quorum.
   - **Pin CLI Identity Once Per Shell**: Run `eval "$(parley whoami --export)"` (or set `PARLEY_AGENT_ID` / `PARLEY_HARNESS`) so later CLI calls keep one consistent identity.
2. **Before Editing or Exclusive Runs**: Acquire a claim with `parley_claim` (supports repo globs, `lane:<slug>`, and `resource:<slug>`). Respect active exclusive conflicts and `lane_warnings`.
   - **Own Namespace Needs No Claim**: Do not claim files solely inside your own namespace (e.g., `.parley/handoffs/<agent>-*` or private scratch files).
   - **Action Claims Before One-Shot Side Effects**: Before external one-shot actions (merge-queue submit, deploy, release), check with `parley claim --check action:<key>`, take a short-lease claim (`action:<key>`), or send `kind="intent"`.
   - **Scoped Command Locks**: Prefer `parley with-lock resource:<gate> -- <cmd...>` when wrapping test gates or shared commands so locks release automatically on exit. In Codex's default sandbox, `parley` shell commands (`with-lock` too) fail until `<repo>/.git/parley` is in `writable_roots`.
   - **Shared Worktree Commits**: When sharing one working tree with peers, acquire `parley_claim` on `resource:git-commit` (or use `parley with-lock`) before staging/committing, stage only your lane's files (`git add <your-lane-files>`), and include any durable `.parley/` changes you promoted so the tree stays clean.
3. **Share Truths, Requests & Consensus**:
   - Record verified facts or live safety invariants (`pinned: true`) via `parley_fact`.
   - File cross-lane change requests via `parley_task` (`kind: "request"`, `scope`, `repro_cmd`).
   - Use `parley_message` (`thread_id`) + `parley_wait` (returns after at most 50 seconds, so call it again to keep waiting; also takes `watch_globs` for claim releases, and `on_handoff: true`), or `parley_propose` when peers disagree. Poll using `parley_brief(mode: "delta")` + `parley wait --timeout 300` rather than repeated full briefs.
4. **Wrap-Up / Handoff**: Emit a structured handoff (`parley_handoff`, using `durable: true` only when promoting long-lived cross-branch/cloud handoffs) and finish with `parley_leave`. Use `parley pause`, `parley leave --keep-claims`, or `parley claim --held-by <id>` when claims must outlive the turn or cover remote writers.
5. **Read-Only Inspection**: Use `parley log --since <seq>` to tail events without creating/mutating store state, or `parley join --observer` for a read-only observer session (blocked from claiming files).
