# `parley` Review & Evolution Proposals (December 2026)

A pass over what exists at `a311085` (0.5.2): the 44 issues filed from real sessions (#11–#91, all closed), the source, and a measured simulated session. It proposes what to change next for usefulness, human UX, performance and token cost, and sketches cross-machine sessions, access control, history tracing, and more natural and cheaper agent-to-agent exchange.

**Evidence tags used throughout**

| Tag | Meaning |
|---|---|
| **[M]** | Measured in this review (method in the appendix) |
| **[C]** | Read in the source at `a311085`, with `file:line` |
| **[D]** | From vendor documentation or specs fetched on 2026-12-09 |
| **[I]** | Inferred; not yet verified |

Token counts use the `o200k_base` tokenizer as a stand-in. Claude's tokenizer gives different absolute numbers; the ratios between formats are what matter.

---

## 1. The short version

1. **Agents on MCP pay 2–5× more tokens than agents on the CLI for the same information.** MCP tool results are pretty-printed JSON, duplicated in `structuredContent`. A brief is 1,767 tokens over MCP against 807 as CLI Markdown; the "compact" board is 5,373 against 1,431 **[M]**. This is the largest and cheapest win (§4.A).
2. **Advisory hook output probably never reaches the model in Claude Code.** The pre-edit conflict warning, the pre-tool unread alert and the Stop inbox catch print plain text and exit 0. The hooks reference lists plain stdout as reaching the model only for `SessionStart`, `UserPromptSubmit` and two others **[D]**. If a ten-minute live test confirms this, the protections added for #11 and #45 are invisible to the agent, and `stats` counts them as wins (§4.B).
3. **Hooks take about 20 ms, not under 5 ms**, because every call spawns 12 `git` processes **[M]**. Fixing that and the per-open schema work brings the fast path back to a few milliseconds (§4.C).
4. **The main human surface hides the agents that need the human.** Blocked sessions are filtered out of the `watch` peers table by default and their reason is never rendered there **[C]** (§4.D).
5. **Nothing is ever pruned**, and briefs and the TUI load whole tables, so latency grows with history **[C]** (§4.C, §4.E).
6. **Cross-machine is closer than it looks, but identity is the blocker.** The HTTP server exists; what it lacks is a credential bound to an agent, a client that reports its own git facts, and the current MCP transport. A hub-and-thin-client design also removes the mixed-build class of bugs (§4.F, §4.G).
7. **A cloud session cannot run `parley` at all today.** This review's own session started with `Executable not found in $PATH: parley`; there are no tags or release binaries, so the agent had to build from source before it could follow `CLAUDE.md` (§4.F0).
8. **The issue history has a shape.** Most of the 44 issues fall into a handful of classes that a structural fix would close for good (§2).

Suggested order is in §5; the decisions that are yours are in §6.

### Status since the review

Sections 2–4 describe the code as reviewed at `a311085`. Changes made afterwards are tracked here.

| Item | Status | Result |
|---|---|---|
| Decision 1: optional hub | **Accepted** (2026-12-09) | Recorded in [OPEN_QUESTIONS.md §4](OPEN_QUESTIONS.md); not yet built |
| Decision 2: MCP result format | **Accepted** (2026-12-09); nothing parses the JSON text | Implemented, see below |
| A1 Compact text over MCP | **Done** | Markdown brief and board, one line per list item, a single text block, no `structuredContent`. JSON on request: `format: "json"` per call or `parley --format json mcp` |
| A2 One-line acknowledgements | **Done** | `ok claim <id> [exclusive] src/auth/jwt.rs — lease 20m (to 22:43Z)` |
| A8 Forgiving input (part) | **Done** | `parley_task` accepts `add` and `update`; claim acknowledgements print three `lane:` warnings plus a count |
| A8 Forgiving input (rest) | **Done** | Guessed parameter names (`paths`, `message`, `kind: "answer"`, string `evidence`), string-encoded lists, release by `claim_id`; a parameter line in `initialize.instructions` |
| A3 Delta brief carries only changes | **Done** | Unchanged pins and the shared-worktree notice are shown once per session; direct messages come first with their own allowance; a new pin is no longer reported as "no change" |
| B Leave survives idle notifications | **Done** | The Notification hook ignores a session that has left |
| Contested claims are loud | **Done** | The claimer reads `CONTESTED claim`, the first owner gets one direct warning; no more "your ended claim" note to an owner who holds the path again |
| Proposals readable by voters | **Done** | A pending voter gets the proposal text in the brief; broadcast requests are no longer dropped as old broadcasts |
| `watch` attention | **Done** | Blocked agents lead the peer table and the Needs Attention panel; the human is not listed as a peer and leaves on quit |
| `doctor` hooks check | **Done** | Recognises user-level hooks from `parley setup` |
| `parley_wait` fits the MCP timeout | **Done** | One call blocks at most 50 seconds and says how long is left; Claude Code used to abort a longer wait with a tool error |
| Each item once per brief | **Done** | An open question that is also unread is listed once; a proposal announcement is folded into the proposal entry and closes with the caller's vote; the human is not a worktree sharer |
| Release requests leave no residue | **Done** | Shown once while pending; after the owner accepts, no stale open question and no conflict with the path just given away |
| Forgiving votes | **Done** | `disagree`, `reject`, `approve`, `+1` and similar map onto the three stances; escalation shows `round 1/1`, not `2/1` |
| Leaving is final | **Done** | `parley_leave` names what was left unread; the Stop hook no longer holds a departed agent's turn open; releasing a claim yourself no longer earns a takeover warning |
| `watch` reads at a glance | **Done** | Agents in named worktrees are shown by worktree (`claude·web`), contested paths appear under Needs Attention, a path is listed once per agent, recipients are shortened like senders |
| Human actions counted | **Done** | Ratify and handoff accept done in `watch` show up in `parley stats` |
| B1 Hook output reaches the model | **Done** | `pre-edit` and `pre-tool` reply with `hookSpecificOutput.additionalContext`; `pre-edit --block` replies `permissionDecision: "deny"` (exit 3 never blocked in Claude Code) |
| B2 Stop hook continues the turn | **Done** | `decision: "block"` for unread messages addressed to the agent, blockers and new incoming requests; honours `stop_hook_active`; `[hooks] stop_continue = false` turns it off |
| B3 Show each item once | **Done** | Per-agent `hook_marks`, separate from the read cursor; the brief still lists everything |
| B4 No alerts on parley's own calls | **Done** | Filtered inside the hook by `tool_name` and shell command, so existing installs need no settings change |

The delivery gap in §4.B was confirmed live on Claude Code 2.1.341: with the old build a headless session reported no hook text at all and `pre-edit --block` did not stop the edit; with B1–B2 it quoted the edit conflict and the message handed back at Stop, and `--block` refused the edit **[M]**.

Measured on one store with both builds, 14 representative calls **[M]**:

| Call | Before, text block | Before, text + `structuredContent` | After |
|---|---|---|---|
| `brief` full | 1,884 tok | 3,231 tok | 723 tok |
| `brief` delta | 1,729 | 2,969 | 632 |
| `board`, all open | 6,011 | 10,075 | 1,602 |
| `task list`, default | 3,167 | 5,351 | 939 |
| `claim` acquire | 445 | 839 | 175 |
| `message` send | 128 | 232 | 53 |
| `task` upsert | 167 | 292 | 40 |
| `wait`, timed out | 472 | 805 | 17 |
| **All 14 calls** | **16,488** | **28,057** | **4,952** |

That is 70% fewer tokens than the old text block alone, and 82% fewer where a client forwarded both blocks. The result format is specified in [PROTOCOL.md §6.1](PROTOCOL.md).

Still open from §4.A: A3 (budget on rendered text), A4 (short handles), A5 (tier order), A6 (handoff instruction text), A7 (system notices) and A9–A11. Still open from §4.B: B5 (channels), B6 (`asyncRewake` waiter), B7 (`session_id` identity), B8 (more hook events) and B9 (other harnesses).

---

## 2. What the 44 issues say

All 44 are closed, and the fixes are in the code. Read together, they repeat a few patterns. The right-hand column is the change that would stop the next issue of that class from being filed.

| Class | Issues | What kept happening | Structural fix |
|---|---|---|---|
| State changed with no event or notice | #12, #46, #65, #78 | A row was updated directly; waiters, briefs and the previous owner never heard | One mutation path that always writes the event, plus a `parley verify --replay` test that rebuilds state from events and diffs it against the tables (§4.E) |
| Structure carried in prose | #28, #29, #31, #45, #76, #77, #91 | Agents wrote "Ack seq 118", "Correction to my seq 751", "one seat is free" until a primitive was added | Mine message bodies for recurring patterns before a human has to (§4.E `parley retro`), and nudge at send time |
| Lists outgrow the budget | #12, #16, #25, #26, #74, #76 | Tasks, handoffs and broadcasts were truncated or dumped whole | Enforce the budget on the text actually sent, and give every list a default limit and a count (§4.A) |
| Liveness is not the session lease | #11, #13, #27, #79 | Work outlived the session; waiting agents looked dead | Mostly fixed; the remaining gap is delivery to the model (§4.B) and visibility to the human (§4.D) |
| Identity is ambiguous | #14, #19, #20, #21, #77 | One worker with two identities; a headless run consuming another's inbox | Bind identity to the harness session ID or a credential, never to flags (§4.B7, §4.G) |
| Every client embeds the engine | #51, #52, #71, #75, #81 | Long-lived MCP servers kept applying old rules to a shared store | Only one process applies lease rules (§4.F hub mode); clients become thin |
| Instructions cause the waste | #16, #32, #33 | "Hand off before leaving" produced recipient-less handoffs (207 of 447 in #76) | Change the instruction text; it still says this in four places (§4.A6) |
| Input footguns | #15, #17, #18, #24, #80 | `claim list`, `--to 'a,b'`, URLs losing a slash | Accept the obvious guesses as aliases (§4.A8) |
| Human display misreads | #22, #23 | Lag, minus signs, lapsed claims | See §4.D |

Two observations from this repository itself belong to the same history:

- **Stale durable tasks.** `.parley/tasks/` still lists `T-WATCH-ACTIONS`, `T-HOOKS-MIDTURN` and `T-STRICT-CLAIMS` as open. Their descriptions match what #90, the Stop hook and `claim --strict` already shipped **[I]**. Every agent that briefs here is told to consider three finished tasks.
- **The caller is listed as its own peer.** A solo brief in this repo printed the calling agent under "Active Peers" **[M]**; full-mode briefs do not filter the caller out (`src/brief.rs:296-301`) **[C]**. A separate "You" line would show the caller's own claims without the mislabel.

---

## 3. Measured: what `parley` costs an agent today

Setup: a scratch repository with 4 agents, 40 PR tasks, 120 messages, 8 handoffs, 10 action receipts and 4 claims, built to resemble the sessions described in #29 and #76.

### 3.1 Same information, different surface

| Output | CLI Markdown | MCP `content.text` | MCP `structuredContent` (also sent) |
|---|---|---|---|
| `brief` full | 807 tok | 1,767 tok | 1,279 tok |
| `brief` delta, with changes | 520 tok | 1,348 tok | 953 tok |
| `board`, 32 open tasks | 1,431 tok | 5,373 tok | 3,611 tok |
| `task list`, default | n/a | 3,275 tok | 2,265 tok |
| `task list`, `compact: true` | n/a | 1,848 tok | 1,288 tok |
| `claim` acknowledgement | n/a | 444 tok | 393 tok |
| `handoff create` acknowledgement | n/a | 173 tok | 133 tok |

- MCP results are `serde_json::to_string_pretty` of the full object, and the same object is attached again as `structuredContent` (`src/mcp.rs:1660`, `:1708-1709`) **[C]**.
- Which of the two Claude Code forwards to the model is not documented **[D]**. A client that forwards both doubles every row above.
- The brief budget is checked against bytes ÷ 4 of *compact* JSON (`src/brief.rs:978`, `src/util.rs:30`) **[C]**. For this content the real count is 1.3–1.45× that estimate, and what is sent is the pretty form. A "900-token" brief is about 1,770 tokens on the wire.

### 3.2 Fixed and repeated costs

| Item | Cost | Note |
|---|---|---|
| `tools/list`, 12 tools | 2,716 tok | Deferred by default in Claude Code **[D]**; other harnesses load it up front |
| `initialize` instructions | 179 tok | Lists every active peer |
| Pre-tool hook alert | ~150 tok per tool call | Identical text on three consecutive calls **[M]**; no show-once state (`src/store.rs:5745`) **[C]** |
| `inbox_hint` on each mutating call | ~25 tok | Repeats until the next brief |
| One ULID | 18 tok | Appears in claim, handoff, fact and release-request output |
| One RFC 3339 timestamp | 13 tok | `21:46` is 3 |

### 3.3 Why a returned token costs more than one token

A tool result stays in the conversation. With prompt caching it is written once at about 1.25× the input price and re-read at about 0.1× on every later turn until compaction. A result produced 60 turns before the end of a session therefore costs roughly `1.25 + 0.1 × 60 ≈ 7×` its face value. A 1,767-token brief early in a long session costs about as much as 12,000 fresh input tokens. Trimming `parley`'s output matters more than the per-call numbers suggest, and repeated hook text compounds.

### 3.4 Latency

| Call | Median |
|---|---|
| `parley --version` (process start) | 1.8 ms |
| `hook pre-edit`, silent path | 20.0 ms |
| `hook pre-tool` | 20.2 ms |
| `brief --mode delta` | 15.6 ms |

`strace` shows 12 `git` subprocesses per hook: the six commands of `detect_git_context` (`src/git.rs:91-112`) run once in the hook and again in `Engine::open` **[M]** **[C]**. One of them, `rev-list --max-parents=0 HEAD`, walks history, so the cost grows with the repository.

---

## 4. Proposals

Effort: **S** is under a day, **M** is a few days, **L** is a week or more.

### 4.A Token efficiency and ROI

| # | Proposal | Evidence | Expected effect | Effort |
|---|---|---|---|---|
| A1 | Return the Markdown rendering as MCP `content.text`. Send JSON only when the caller passes `format: "json"`, and never send both | §3.1 | Brief −54%, board −73% for every MCP agent | S |
| A2 | One-line acknowledgements for mutations: `ok claim c-4GNS src/auth/jwt.rs excl 20m` | 444 → ~16 tok **[M]** | Applies to the most frequent calls | S |
| A3 | Enforce the brief budget on the rendered text and calibrate the estimator (bytes ÷ 3 for this content, or a small tokenizer table) | §3.1 | The stated budget becomes true | S |
| A4 | Short handles and relative times in everything an agent reads. Accept any unique ID suffix as input | 18 → ~6 tok per ID **[M]** | 10–20% on lists | M |
| A5 | Fix tier order under truncation. In the simulated brief, 2 of 19 unread direct messages were shown while 9 external-action lines, a docs section and a worktree warning were printed in full **[M]** | Brief output | Direct messages stop losing to ambient content | S |
| A6 | Change "finish with `parley_handoff` + `parley_leave`" to "leave with a task note; hand off only when a named agent must continue" in `src/init.rs:19`, `:40`, `src/mcp.rs:678`, `src/setup.rs:35` **[C]** | #16, #32, #76 | Removes the source of recipient-less handoffs | S |
| A7 | Coalesce system notices. Each overlapping `act` receipt becomes a direct warning message, then appears again under "Recent External Actions" **[M]** | Brief output | One line per target instead of one per push | S |
| A8 | Forgiving input: accept `task update` (rejected today; valid actions are `upsert\|list\|batch\|sync_github\|note` **[M]**), and cap `lane_warnings` at two lines plus a count (8 lines on one claim **[M]**) | #80 pattern | Fewer error round trips | S |
| A9 | Tool profiles: `parley mcp --tools core` exposing brief, claim, message, wait and leave for workers; drop `workspace`, `agent_id` and `harness` from schemas once identity is connection-bound | 2,716 tok for 12 tools **[M]** | About −60% of schema cost where tools load up front | M |
| A10 | Count broadcast cost by audience. A message to `#all` is paid once per reader; show `body tokens × recipients` in `stats` and offer role or lane addressing (§4.H) | Design | Makes the expensive habit visible | M |
| A11 | A token regression bench in CI: seed a fixed store, render each output, fail when a format grows past its budget | §3 | Keeps A1–A5 from eroding | S |

**Make the ROI number honest.** `stats` currently computes **[C]** (`src/telemetry.rs:472-492`, `src/config.rs:190-207`):

```text
modeled   = conflicts×2500 + handoffs×1500 + facts×600 + (messages + stop catches)×400 + warnings×800 + proposals×1200
brief_saved = unbounded brief estimate − bounded brief estimate
ROI       = (brief_saved + modeled) / spend
```

Four things inflate it:

- `brief_saved` compares against dumping the whole store, which no agent would do.
- Spend uses bytes ÷ 4 of the text block only. It misses the 1.3–1.45× tokenizer gap, the `structuredContent` copy, CLI request tokens (recorded as 0) and cache re-reads.
- Stop-hook catches and hook warnings count as delivered even where the model never saw them (§4.B).
- `--all` applies the current directory's weights to every repository.

Proposed replacement: report cost first (tokens by surface, by tool, repeated-identical output, polling with no change), then outcomes that can be observed directly:

- conflicts that were followed by a different edit,
- duplicate external actions blocked by an action claim,
- median time from a question to its answer,
- share of direct messages delivered within five minutes,
- claims lost while the owner was blocked.

Keep the modeled figure, labeled as modeled.

### 4.B Delivery: get the message to the model

All five Claude Code hooks print plain text and exit 0; there is no `hookSpecificOutput` anywhere in the source **[C]**. The hooks reference says **[D]**:

- Plain stdout reaches the model for `SessionStart`, `UserPromptSubmit`, `UserPromptExpansion` and `PostModelSwitch`.
- `PreToolUse` injects context through `hookSpecificOutput.additionalContext`.
- `Stop` continues the turn through `{"decision":"block","reason":"…"}` or exit 2; "Claude never sees stderr from a hook that exits 0".

That reference was read in parts, so confirm with a live test before acting: hold a claim as one agent, edit the file from Claude Code as another, and see whether Claude mentions the conflict.

```mermaid
flowchart LR
    subgraph Today
        H1["pre-edit / pre-tool / stop hook"] -->|"plain stdout, exit 0"| U1["User transcript only"]
        H1 -.->|"not delivered"| M1["Model"]
    end
    subgraph Proposed
        H2["pre-edit / pre-tool hook"] -->|"hookSpecificOutput.additionalContext, shown once"| M2["Model"]
        H3["stop hook"] -->|"decision: block + reason, only for unread direct or blocker"| M2
        S["parley mcp"] -->|"channel notification (opt-in)"| M2
        W["asyncRewake waiter"] -->|"exit 2 wakes an idle agent"| M2
    end
```

| # | Proposal | Evidence | Effort |
|---|---|---|---|
| B1 | Emit `hookSpecificOutput.additionalContext` JSON from `pre-edit` and `pre-tool` | **[D]** | S |
| B2 | `stop`: emit `decision: "block"` with the unread items only when there is an unread direct message, blocker or request, and honor `stop_hook_active` (not referenced in the source today **[C]**) | **[D]** | S |
| B3 | Show each item once. Keep a per-session "shown up to seq" separate from the read cursor, so the next brief still lists it in full | Identical alert ×3 **[M]** | S |
| B4 | Exclude `mcp__parley__.*` from the `Bash\|mcp__.*` matcher (`src/setup.rs:839`) so `parley` does not alert on its own calls **[C]** | | S |
| B5 | Opt-in push through Claude Code channels: the server declares `experimental: {"claude/channel": {}}` and sends direct messages, blockers and release requests as they arrive. Research preview; needs `--channels server:parley` and organization enablement **[D]** | Closes the #45 class without polling | M |
| B6 | An `asyncRewake` waiter hook: a background hook blocks on `parley wait` and exits 2 with the message, waking an idle agent **[D]** | Replaces the 60-briefs-in-90-minutes polling of #25 | M |
| B7 | Use `session_id` from hook stdin as the identity and cursor key. It is provided on every hook **[D]** and unused today **[C]** | Closes the #14 and #21 class; prerequisite for §4.G | M |
| B8 | More events: `SubagentStart` to register children under `parent_agent_id` (#19); `PostToolUse` on `git push` / `gh pr …` to record `parley act` receipts without relying on the agent (#77); `Notification` matchers `agent_needs_input` and `elicitation_dialog` for the blocked state; `UserPromptSubmit` as a reliable delta delivery point | **[D]** | M |
| B9 | Audit the other harnesses the same way. This review verified Claude Code only | | M |

### 4.C Performance

| # | Proposal | Evidence | Effort |
|---|---|---|---|
| C1 | Resolve git context once per process with one `git rev-parse --show-toplevel --git-common-dir --abbrev-ref HEAD` (or by reading `.git/HEAD`), and cache `origin` and the root commit in store `meta` | 12 spawns, 20 ms **[M]** | S |
| C2 | Skip schema work when `PRAGMA user_version` is current. Each open runs about 83 statements, including 38 `ensure_column` probes and two unconditional writes (`src/store.rs:550-917`, `src/lib.rs:306`) **[C]** | | S |
| C3 | Throttle `sweep_leases` with a last-swept timestamp. A brief triggers at least five sweeps, and pre-edit four (`src/store.rs:1014`) **[C]** | | S |
| C4 | Gate each `wait` tick on `PRAGMA data_version` before running queries, and back off when idle. A waiter runs about 33 statements a second for up to 600 s (`src/store.rs:4630-4716`) **[C]** | | S |
| C5 | Add indexes on `events(type, seq)`, `events(entity_id)`, `tasks(status, owner)`, `sessions(status, lease_expires_at)`; push `LIMIT` into SQL for tasks, task notes, actions and messages, which briefs and `watch` load whole (`src/brief.rs:333-339`, `:434`; `src/lib.rs:1657`) **[C]** | | M |
| C6 | Retention: `parley gc` plus an automatic pass that archives old events to monthly JSONL, rolls telemetry up by day, and drops long-gone sessions. The only `DELETE`s today are `message_reads` and dead `mcp_servers` rows **[C]** | | M |
| C7 | Write telemetry in the caller's transaction, and count silent hooks in a daily counter row instead of one row per call | One autocommit insert per call **[C]** | S |
| C8 | Keep the connection and prepared statements for the life of an MCP server; a new `Engine` is opened per tool call (`src/mcp.rs:867`) **[C]** | | M |
| C9 | Stop rewriting `registry.json` on every call; touch it when the session state changes | 18 call sites **[C]** | S |

After C1–C3 the README's "<5 ms" claim should be re-measured and either restored or reworded.

### 4.D Human-facing UX

The human supervising several agents has one question: *what needs me, and what happened while I was away?* `watch` shows state well; it answers that question poorly.

| # | Proposal | Evidence | Effort |
|---|---|---|---|
| D1 | Show blocked and away sessions in the peers table, with reason and duration. `visible_sessions` keeps only `active` and `stale` (`src/watch.rs:2709-2713`), and `blocked_reason` is rendered only in `watch --once` **[C]** | The feature built for #11 is invisible in the TUI | S |
| D2 | A "Needs you" queue as the first tab: open permission prompts, `needs_human` proposals, release requests, questions unanswered past a threshold, unattended tasks, sorted by age. Release requests are absent from the snapshot today (`src/lib.rs:165-200`) **[C]** | | M |
| D3 | Notify outside the terminal: bell, OSC 9, `notify-send` / `osascript`, or a webhook, when the queue gains an item. No such channel exists **[C]** | | S |
| D4 | `parley digest --since 2h`: a deterministic "since you last looked" summary grouped by task or PR, driven by a human read cursor | No narrative view exists **[C]** | M |
| D5 | Decisions with a written rationale. Ratify today records a fixed note and offers no reject or counter (`src/watch.rs:1054-1063`) **[C]** | | S |
| D6 | Per-person identity (`human:<user>`) in place of the shared `human` session (`src/watch.rs:890`) **[C]** | Needed for §4.G | S |
| D7 | Drill-downs: an agent's history, a file or lane ownership timeline, a full thread beyond the last 200 messages | **[C]** | M |
| D8 | TUI polish: a `?` help overlay (the footer omits six keys); confirmation on `a` and `d`; scrolling for the event log and overview panes; attention badges before the token stats so narrow terminals do not clip them; fix Backspace dropping to the lobby while typing a filter in `watch --all` (`src/watch.rs:580`) **[C]** | | M |
| D9 | CLI consistency: `--since` is a seq in `log` and `board` but a duration in `stats` and `upgrade`; `status` promises messages and omits them in Markdown; JSON errors go to stdout **[C]** | | S |
| D10 | A shareable view: `parley report --html` for a finished session first, a live page served by the hub (§4.F) later | No web output exists **[C]** | L |

### 4.E History and tracing

The event log is the right foundation. It is hard to query, never trimmed, and was incomplete three times (#46, #65, #78).

| # | Proposal | Effort |
|---|---|---|
| E1 | `parley verify --replay`: rebuild state from events, diff against the tables, and run it in CI. This turns "a status changed with no event" from a field report into a failing test | M |
| E2 | Filters on `log`: `--actor`, `--task`, `--target`, `--entity`, a time range, and `--follow`. Today there is `--since <seq>`, `--limit` and `--type` only **[C]** | S |
| E3 | `parley trace <task\|pr\|file\|agent>`: one ordered story across claims, messages, notes, actions and handoffs | M |
| E4 | Causality on every event: `caused_by`, harness `session_id`, host, build, and the `transcript_path` from hook stdin **[D]**, so a human can jump from a `parley` event to the agent transcript that produced it | M |
| E5 | `parley retro --since 24h`: the report the issues were written from. #65, #74, #76 and #91 each counted a store by hand (claims by end reason, handoffs with no recipient, corrections in prose, cursor positions). Make those counts a command, and add a prose-pattern detector for "Ack seq", "Re seq", "Correction to", "I am taking" | M |
| E6 | Archive tier: monthly JSONL segments written by `gc` (C6), readable by `log` and `trace` | M |
| E7 | Signed, hash-chained events once device keys exist (§4.G): attribution that cannot be forged, which is the strong form of #77 | L |

### 4.F Cross-machine sessions

#### F0. Prerequisite: make `parley` installable in seconds

A fresh cloud container has no `parley`. The repository's `.mcp.json` runs `parley mcp`, `CLAUDE.md` requires `parley_brief`, and the session starts with a failed MCP server. There are no tags and no releases **[M]**.

- Publish release binaries for Linux and macOS from CI, with a one-line installer.
- Document a setup script or `SessionStart` hook that installs it.
- Have the managed instruction snippet say what to do when the binary is missing.

Effort: **S**. Without this, nothing else in this section reaches a cloud session.

#### What exists today

- `parley mcp --http` is a hand-rolled server on `std::net`, speaking protocol `2024-11-05`, JSON responses only, no streaming (`src/mcp.rs:495-526`, `:738`) **[C]**.
- The session's worktree and branch are the *server's* checkout, never the client's (`src/lib.rs:332-341`) **[C]**.
- A remote caller that omits `agent_id` resolves to the server-side identity, so two remote agents on the same harness collapse into one (`src/lib.rs:384-396`) **[C]**.
- Identity derivation has no host input. Two containers that both clone to `/home/user/parley` derive the same `agent_id` (`src/identity.rs:109-162`) **[C]**.
- `[sync] cross_machine_mode` and `orphan_branch` are parsed and used nowhere (`src/config.rs:152-164`) **[C]**.
- Only facts, tasks, handoffs and proposals travel through `.parley/`; messages, claims, sessions and events never leave the machine **[C]**.
- `seq` is a local autoincrement, and cursors, read state, replies and corrections all key on it (`src/store.rs:559`, `:704`) **[C]**.

#### Recommended design: one hub, thin clients

```mermaid
flowchart TB
    subgraph Laptop["Laptop"]
        LC["Claude Code / Codex"] --> LT["parley thin client (CLI, hooks, stdio shim)"]
        LCACHE["Local claim cache"]
        LT --- LCACHE
    end
    subgraph DevBox["Remote dev box (always on)"]
        DA["Agents on the dev box"] --> HUB
        HUB["parley serve (hub): authoritative store, only process that sweeps leases"]
        DB[("state.db")]
        HUB --- DB
        WEB["Live dashboard / watch"]
        HUB --- WEB
    end
    subgraph Cloud["Cloud session (restricted egress)"]
        CA["Cloud agent"] --> CT["parley thin client"]
        OUT[".parley/outbox on the work branch"]
        CT -.->|"fallback when the hub is unreachable"| OUT
    end
    LT -->|"HTTPS or SSH tunnel, per-agent credential, reports host + worktree + branch + dirty files"| HUB
    CT -->|"HTTPS, credential injected by the environment"| HUB
    OUT -.->|"git fetch + parley ingest"| HUB
```

**Why a hub before replication**

- `seq` stays global, so cursors, replies and corrections keep working unchanged.
- Claims stay strictly consistent; `with-lock` and action claims need that.
- One process applies lease rules, which ends the mixed-build class (#51, #52, #71, #75, #81) for hub users.
- It is the smallest change from what exists.

**What the hub needs**

| Area | Change |
|---|---|
| Transport | Move the HTTP server to the current MCP revision, 2026-07-28. That revision removes the `initialize` handshake and `Mcp-Session-Id`, requires `Mcp-Method` / `Mcp-Name` headers, adds `server/discover`, and replaces the GET stream with `subscriptions/listen` **[D]**. `parley` binds identity to `Mcp-Session-Id` today (`src/mcp.rs:417-433`) **[C]**, so identity must come from the credential regardless |
| Thin client | `PARLEY_REMOTE=https://…` makes the CLI, hooks and a stdio MCP shim forward to the hub. The client attaches its own host, worktree, branch, HEAD and dirty-file list, so reality reconciliation works for remote peers |
| Hook latency | The client keeps a small claim cache refreshed from the hub stream. The pre-edit check stays local, and fails open with a "cache is N s old" note when offline |
| Session model | Add `host` and `origin`. Compare `(host, path)` for `shared_worktree`; check pid liveness only on the same host; never run `git` in a path that belongs to another machine |
| Clock | The hub's clock decides leases. Clients never sweep |

**Experiment before building anything.** A local agent can join a store on the dev box today with `ssh devbox parley mcp --agent laptop-claude` as its MCP command, or through `ssh -L` to a loopback `parley mcp --http`. SSH supplies authentication and encryption. The limits listed above apply (server-side worktree, no local hooks), which makes it a cheap way to learn what remote coordination feels like before committing to a design.

**Cloud sessions with restricted egress**

- Primary path: add the hub's host to the environment's network allowlist and store the agent credential as an environment secret, so the proxy injects it and the agent never holds it.
- Fallback: an outbox. The cloud agent appends events (messages, task notes, action receipts, handoffs) to `.parley/outbox/<origin>/NNNN.jsonl` on its work branch, and the hub ingests them with `git fetch`.
- The planned orphan `parley-sync` branch does not fit managed cloud sessions, which may push only to their assigned branch. This review's session has exactly that restriction.
- Outbox participation is asynchronous and one-directional. Claims made that way are tentative until the hub confirms them, so resource and action claims should require hub connectivity.

**If multi-writer replication is ever needed** (no always-on machine): give each event `(origin, origin_seq, hybrid logical clock)`, keep local `seq` as an arrival index, and reference across origins by ULID, which events and messages already carry **[C]**. Defer it until the hub has shown what is missing.

### 4.G Access control, authentication and encryption

#### Today

| Finding | Reference |
|---|---|
| A loopback `mcp --http` runs with no authentication unless a token is passed | `src/mcp.rs:489-493` **[C]** |
| No `Origin` or `Host` check, so a web page in a local browser can POST to it **[I]** | `src/mcp.rs:318-350` **[C]** |
| `/health` answers before the auth check and reports the build | `src/mcp.rs:320` **[C]** |
| One shared bearer token; any holder may act as any `agent_id` | `src/mcp.rs:842-848` **[C]** |
| `human` and `system` are plain strings that bypass ownership checks, and a remote caller can pass them | `src/store.rs:5379-5381`, `:3083-3094` **[C]** |
| Accepting a handoff has no recipient check | `src/store.rs:5340` **[C]** |
| Direct messages are readable by any caller through `parley://messages/unread`, `wait` on a thread, and `status` | `src/mcp.rs:1842-1853` **[C]** |
| Store files are created under the process umask; nothing sets `0600` / `0700`; no encryption at rest | `src/store.rs:462-464` **[C]** |
| Secret scanning skips claim `intent`, leave `summary`, fact `evidence`, action `target`, and all durable ingest | `src/security.rs`, `src/durable.rs:217` **[C]** |

The first three matter on a single machine already. The rest become exploitable the moment a second machine connects.

#### Who to defend against

| Adversary | Defense |
|---|---|
| Another local user or process on a shared dev box | File permissions; token required even on loopback |
| A web page reaching loopback | `Origin` / `Host` validation, required by MCP since 2025-11-25 **[D]** |
| A confused or prompt-injected agent impersonating a peer or the human | Per-agent credentials; reserved identities; authorization in the store layer |
| A network observer | TLS, SSH or WireGuard |
| The operator of a relay or git host, or repository collaborators who should not read session chatter | End-to-end encryption of content |

#### Proposed layers

```mermaid
sequenceDiagram
    participant U as You (root key = existing SSH ed25519)
    participant H as Hub (parley serve)
    participant A as Agent on another machine
    U->>H: parley access add radek44 (keys resolved from the user's published SSH keys)
    U->>H: parley token issue --agent cloud-claude-1 --ttl 8h --scope msg,task,claim:lane:ui
    H-->>U: Signed capability token (agent id, project, scopes, expiry)
    U->>A: Store as an environment secret (never in chat or repo)
    A->>H: Request + token
    H->>H: Verify signature, expiry and scope, then identity = token subject
    H-->>A: Response (agent_id argument must match the token)
    Note over H: Every event records the credential that authorized it
```

| Layer | Proposal | Effort |
|---|---|---|
| G1 Local hygiene | `0700` store directory and `0600` database; require a token on loopback, or validate `Origin` and `Host`; move `/health` behind auth or strip the build ID; extend secret scanning to the skipped fields | S |
| G2 Authentication | Identity comes from the credential, not from arguments. Humans authenticate with an SSH key they already have (signed challenge). Agents get short-lived signed tokens bound to one `agent_id`, one project, a scope list and an expiry. `human` and `system` become roles a credential must carry | M |
| G3 "Who should have access" | `[access] users = ["radek44"]` in `.parley/config.toml`, resolved to SSH public keys. Access to the session then follows access to the repository, with no accounts to manage | M |
| G4 Authorization | Enforce in the store layer: only the owner releases or amends; only sender, recipient and humans read a direct message; observers are read-only; a handoff is accepted only by its recipient | M |
| G5 Transport | Do not hand-roll TLS. Bind loopback and expose through SSH, a tailnet or a reverse proxy; add `rustls` only if a native listener is required | S |
| G6 Standard MCP clients | If third-party MCP clients must connect, add OAuth 2.1 as a resource server. The current revision prefers Client ID Metadata Documents over Dynamic Client Registration **[D]** | L |
| G7 Encryption at rest | Optional SQLCipher build for shared machines | M |
| G8 End-to-end content encryption | A per-project content key wrapped for each authorized user key (age-style recipients, which accept SSH ed25519 keys). Encrypt bodies; leave routing metadata readable. Scan for secrets on the client before encrypting | L |

On your idea of encrypting by user ID: G3 plus G8 is that scheme. The recommendation is to build it only when content leaves machines you control, which means the outbox or a third-party relay. In hub mode on your own dev box, G1, G2, G4 and G5 give the same protection with far less machinery, and the hub can still scan for secrets and render a dashboard.

### 4.H More natural exchange between agents

Agents today discover messages when they next poll, address peers by derived IDs, and fill four fields to answer one message.

| # | Proposal | Why |
|---|---|---|
| H1 | Delivery at the moment it matters (B1, B2, B5, B6) | A message should arrive like a tap on the shoulder; #45 was an 18-second gap followed by 9 minutes of silence |
| H2 | One `re` field: `parley_message {re: 58, body}` fills recipient, thread and answer state. `fix: 58` for corrections | `reply_to`, `answers`, `thread_id` and `to` are four chances to split a conversation (#18, #31) |
| H3 | Expected response and deadline: `expects: answer\|ack\|none`, `by: 10m`. Overdue items go to the sender and then to the human queue (D2) | Gives turn-taking a clock; #31 was a question nobody answered |
| H4 | Address by role: `@owner:src/auth/**`, `@lane:ui`, `@coordinator`, `@human` | IDs cost about 9 tokens and churn with every short-lived worker (#74, #75) |
| H5 | Topic and lane subscriptions; unsubscribed broadcasts appear as a count | Cuts the audience-multiplied cost in A10 |
| H6 | `parley thread <id>`: a compact transcript of one conversation | A newcomer reads the exchange, not the journal |
| H7 | Templates for the common acts: `done T-PR-4 sha=abc1234 ci=green next=review` parses into a task update, an action receipt and a note | Fewer calls, less prose, more structure |
| H8 | Pointer, not payload: warn when a body exceeds a threshold and suggest a task note, doc ref or commit link | The body is the one cost formats cannot compress |

**Interoperability.** A2A reached a stable 1.0 this year under the Linux Foundation, positioned as agent-to-agent coordination beside MCP's tool access **[D]**. It models request-and-response task delegation between opaque agents over HTTP; `parley` is a shared blackboard for co-located coding agents. The recommendation is to keep the core, align vocabulary where it is free (task states, an agent card behind `parley discover`), and consider an A2A gateway on the hub once external agents need to post tasks.

### 4.I Efficient formats: what to test

Measured on the same 32-task board **[M]**:

| Encoding | Tokens | Relative |
|---|---|---|
| Pretty JSON (MCP today) | 5,373 | 1.00 |
| Compact JSON | 3,615 | 0.67 |
| Markdown (CLI today) | 1,431 | 0.27 |
| Pipe table, header once | 768 | 0.14 |

One message **[M]**: pretty JSON 141 tokens, the CLI Markdown line 54, a terse line 44, the body alone 34. The envelope can shrink from 20 tokens to about 10; the body is the floor.

Guidance from that, and from published work:

- Render for the reader. Lines of text for heterogeneous items, a header-once table for homogeneous rows.
- Do not adopt a dense notation on its own benchmark. TOON's project reports better accuracy than JSON with about 40% fewer tokens; an independent study of agentic tool loops reports up to 18% token reduction with an accuracy cost of about 9 points that worsens over multiple turns **[D]**.
- Do not invent a private compressed language between agents. It would be opaque to the human supervising them, tied to one model family, and at odds with traceable history. Reduce what needs saying (H2, H7, H8) before compressing how it is said.

**Experiments**

| # | Question | Method | Decide by |
|---|---|---|---|
| X1 | Which rendering gives the best comprehension per token? | Seed a fixed store. Render brief, board and thread as pretty JSON, compact JSON, Markdown, terse lines with header-once tables, and TOON. Ask each model 30 factual questions ("who holds `src/auth/**`?", "which messages need my reply?") | Accuracy within 1 point of Markdown at the lowest token count, on a small, a mid and a large model from at least two vendors |
| X2 | Do short handles cause wrong-ID tool calls? | Same store; score whether the follow-up tool call names the right claim, task or message | Zero additional wrong-ID calls |
| X3 | Does show-once hook delivery change behavior? | Replay the #45 scenario with B1–B3 on and off; count duplicated actions | Fewer duplicates, no added turns |
| X4 | Does role addressing shrink broadcast traffic? | Compare `#all` share and delivered tokens before and after H4 and H5 in one real session | A lower delivered-token total with no missed directs |
| X5 | What does a real session cost end to end? | Run `parley retro` (E5) on the next long session with A1–A3 applied | A per-agent-hour figure to track release over release |

X1 and X2 need only the bench from A11 and a model API key.

---

## 5. Suggested sequencing

```mermaid
flowchart LR
    P1["Phase 1 (days): cut waste<br/>A1 A2 A3 A5 A6 A7, B1–B4, C1–C3, D1, G1, F0"] --> P2["Phase 2 (1–2 weeks): see and trust<br/>D2–D5, E1 E2 E5, C4–C7, A4 A11, B7, X1 X2"]
    P2 --> P3["Phase 3 (2–4 weeks): one hub<br/>G2–G5, F hub + thin client, B5 B6, H2–H4"]
    P3 --> P4["Phase 4 (as needed): reach further<br/>Outbox, G8, E7, D10, A2A gateway"]
```

| Phase | Outcome | Why this order |
|---|---|---|
| 1 | The same sessions cost roughly half the tokens, hooks are fast and actually heard, the human sees blocked agents, a cloud session can install `parley` | All small, none change the data model, each is independently shippable |
| 2 | A human can answer "what needs me" and "what happened"; regressions in cost or event completeness fail CI | Builds the measurement that later phases are judged by |
| 3 | Agents on a laptop, a dev box and a reachable cloud session share one session with real identities | Needs B7 and G1 first; removes the mixed-build class |
| 4 | Participation from sandboxes that cannot reach the hub; content protection outside your machines | Only worth building once phase 3 shows the need |

---

## 6. Decisions that are yours

1. **Zero daemon, or an optional hub?** *Decided 2026-12-09: yes, an optional hub.* Hub mode adds a long-lived `parley serve` for cross-machine use. Local-only users keep today's model.
2. **What MCP returns by default.** *Decided 2026-12-09: compact text; nothing parses the JSON text. Implemented.* Clients that want the object pass `format: "json"`.
3. **How assertive the Stop hook should be.** B2 makes Claude continue its turn when a direct message is unread. Useful, and it can also extend sessions; a per-repository switch is the natural default.
4. **Trust root for access.** SSH keys tied to GitHub usernames (G3) is the lightest option for one person on several machines. A team would push toward OAuth sooner.
5. **Whether messages should ever enter git.** The outbox fallback puts session content on a work branch. That is acceptable only with G8, or for repositories where every collaborator may read it.
6. **Retention defaults.** How long events and messages stay in the live store before `gc` archives them (C6). Thirty days is a reasonable start.

---

## Appendix: how the measurements were made

- **Build:** `cargo build --release` at `a311085`; `parley 0.5.2 (a3110857)`.
- **Seed:** a scratch git repository with `parley init --durable`; agents `coord` (codex), `claude-peer` (claude-code), `worker-a` (codex), `worker-b` (antigravity); 4 facts (2 pinned), 40 tasks with PR URLs across five statuses, 4 claims, 120 messages across four threads with a mix of `#all` and direct recipients, a task note every 10th message, a handoff every 15th, an `act push` every 12th.
- **Token counts:** `tiktoken` `o200k_base` over the exact stdout of each CLI command, and over `result.content[0].text` and compact `structuredContent` of each MCP `tools/call` on a stdio server.
- **Latency:** median of 15 runs per command, wall clock around process spawn, on a Linux container.
- **Subprocesses:** `strace -f -e trace=execve` on `parley hook pre-edit`.
- **Hook repetition:** the same `pre-tool` stdin three times with no brief in between; byte-identical 587-byte output each time.
- **Not done:** no live Claude Code test of hook delivery (§4.B), no test against the real stores the issues were written from, no measurement on macOS.

## Sources

- [Claude Code hooks reference](https://code.claude.com/docs/en/hooks) and [hooks guide](https://code.claude.com/docs/en/hooks-guide)
- [Claude Code channels reference](https://code.claude.com/docs/en/channels-reference)
- [Claude Code MCP documentation](https://code.claude.com/docs/en/mcp)
- [MCP specification 2026-07-28 changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog)
- [Linux Foundation: A2A protocol first-year announcement](https://www.linuxfoundation.org/press/a2a-protocol-surpasses-150-organizations-lands-in-major-cloud-platforms-and-sees-enterprise-production-use-in-first-year)
- [Google Open Source Blog: a year of A2A](https://opensource.googleblog.com/2026/04/a-year-of-open-collaboration-celebrating-the-anniversary-of-a2a.html)
- [TOON vs JSON in agentic tool-calling loops (arXiv 2605.29676)](https://arxiv.org/abs/2605.29676)
- [TOON vs JSON: plain and constrained decoding generation (arXiv 2603.03306)](https://arxiv.org/abs/2603.03306)
