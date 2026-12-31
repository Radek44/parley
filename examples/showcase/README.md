# Showcase: three agents, one repository

A reproducible demo of what `parley` does. Three coding agents add one feature to a small
service at the same time, each in its own git worktree. They cannot see each other's
uncommitted code, they all need the same documentation file, and the test suite can only
run once at a time. A person follows along in `parley watch` and makes the one decision
that needs a person.

Any mix of harnesses works (Claude Code, Codex, Cursor, Antigravity). The run recorded
below used three Claude Code sessions, and other mixes haven't been recorded.

## Set it up

You need `git`, `python3` and a clone of this repository. Connect your agents once per
computer, then build the demo from the root of the clone:

```bash
parley setup
examples/showcase/setup.sh ~/harbor-demo
```

The script needs `parley` on your `PATH`. It creates `harbor`, a task tracker with a Python standard-library API, a static
web page and end-to-end tests, then:

- adds worktrees `harbor-web` (branch `web`) and `harbor-qa` (branch `qa`),
- runs `parley enable`, so all three worktrees share one coordination store,
- pins one rule: the tests bind port 8765, so run them under
  `parley with-lock resource:test-port`.

## Run it

Open four terminals.

| Terminal | Directory | Start | Prompt |
|---|---|---|---|
| 1 | `~/harbor-demo/harbor` | your agent (`claude`, `codex`, ...) | API prompt |
| 2 | `~/harbor-demo/harbor-web` | your agent | Web prompt |
| 3 | `~/harbor-demo/harbor-qa` | your agent | QA prompt |
| 4 | `~/harbor-demo/harbor` | `parley watch` | you |

None of the prompts mentions a parley command. The agents learn about each other from
the tool descriptions and, in Claude Code, from the brief at the start of the session.

**API prompt**

> You are the API engineer on harbor, a small task tracker (see README.md). Add an optional due date to tasks, end to end on the server: the model, the store, request validation (reject a bad date with 400) and the Task table in docs/API.md. Extend tests/test_api.py for it and run the suite. Two other agents are working right now in sibling git worktrees, one on the web UI and one on QA. They depend on the JSON contract you choose, so publish it before you write code and answer their questions. When the tests pass, commit on your branch and hand off to QA.

**Web prompt**

> You are the front-end engineer on harbor, a small task tracker (see README.md). Show each task's due date in the web UI (web/app.js and web/index.html) and highlight overdue tasks. The API engineer is adding the field right now in another git worktree, so you cannot see their uncommitted code: get the exact field name and format from them through parley instead of guessing. Also describe the new display in the "Web UI" section of docs/API.md. Commit on your branch and hand off when you are done.

**QA prompt**

> You are the QA engineer on harbor, a small task tracker (see README.md). Two engineers are adding task due dates right now in sibling git worktrees, one on the API and one on the web UI. Your job: (1) make sure the team agrees on how dates are represented: if nobody has proposed a rule yet, open a proposal so it is voted on and recorded; (2) when the API engineer hands off, merge their branch into yours, run the test suite and report the result to both of them; (3) add a "Testing" section to docs/API.md that explains how to run the suite safely. Commit on your branch and hand off when you are done.

In `parley watch`, press `5` to read the proposal, then `a` and `y` to ratify it. `4` shows the
conversation, and `1` returns to the overview. An agent waiting on a permission prompt
shows up as `[BLOCKED]` under Needs Attention.

## What happens

```mermaid
sequenceDiagram
    autonumber
    participant W as Web agent (branch web)
    participant A as API agent (branch main)
    participant Q as QA agent (branch qa)
    participant P as parley store
    participant H as Human (parley watch)

    W->>P: claim web/** and docs/API.md
    W->>A: question: exact field name and format?
    A->>P: claim harbor/*.py, tests, docs/API.md
    P-->>W: warning: API also claimed docs/API.md
    Q->>P: proposal dates.format ("YYYY-MM-DD" or null)
    A->>P: contract published to everyone
    A->>W: answer + "keep to your section of docs/API.md"
    A->>P: vote agree
    H->>P: ratify (becomes the fact dates.format)
    W->>P: commit, release claims, handoff to QA, leave
    A->>P: tests under resource:test-port, commit, handoff to QA, leave
    Q->>P: merge main and web, tests under the lock, claim docs/API.md
    Q->>P: report, handoff, leave
```

## What we measured

Two runs on 2026-12-11, each with three Claude Code sessions started within two seconds
of each other.

| | Run 1 | Run 2 |
|---|---|---|
| First prompt to last agent done | 5 min 35 s | about 1 min 30 s |
| Field name and format | Agreed before any code was written; ratified by the human | Same |
| Messages between agents | 6 | 6 |
| Tests after merging the branches | 9 pass | 7 pass |
| Merging the three branches | Clean | One conflict in `docs/API.md`, resolved by keeping both sections |
| Coordination cost, all three agents | 15.7k tokens | 16.2k tokens |

About 8.6k of the coordination cost is the tool list each agent loads once.

The conflict in run 2 is worth reading closely. All three agents claimed `docs/API.md`,
were told about each other, and agreed to edit one section each. Two of them then added
their section at the end of the file, in different worktrees, and git cannot tell which
comes first. In run 1 the QA agent merged the other branches before adding its section,
and there was nothing to resolve. parley now warns when a file is claimed from two
worktrees and advises taking turns: whoever edits second merges the first one's branch
before editing. It is advice, and git still decides whether the branches merge.

Your run will differ in order and wording. What parley adds is the overlap warning on
`docs/API.md`, a way to ask across worktrees, the vote, the lock around the test port, and
the handoffs.

## Clean up

```bash
rm -rf ~/harbor-demo
```
