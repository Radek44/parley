# Changelog

This file lists what changes for people who use parley. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

## 0.8.0 - 2026-12-31

Changes since 0.7.0, which was a tag without a release.

### Before you upgrade

- **Upgrade all agents on a computer together.** parley 0.7 stops with an error on a store or shared file that holds a handoff without a test result. The new version can create such handoffs.
- **Restart open Claude Code windows** after the upgrade. Until then they keep the old way of naming agents. Separate names for several windows need Claude Code 2.1.214 or newer.
- **Codex:** in Codex's default sandbox, `parley` commands in the shell now stop with an error until you [allow the store's folder](README.md#allow-parley-in-codexs-sandbox). Before, they used a second store that the other agents didn't see.
- **`.parley/local` in a git repository is no longer used.** `parley doctor` tells you if you have one. `parley --store .parley/local log` lists what is in it. If you want to keep using it, set `PARLEY_DIR` to that folder for every agent.
- **Shared stores, shared pools and a looser secret scan** are now set only in your own `~/.parley/config.toml`. These settings in a repository are ignored with a warning that says what to do.
- **The hook that runs before an edit** now needs parley to be switched on in the repository, like all other hooks. If you only have a store there, run `parley enable` or `parley init`.
- `parley disable` and `parley init --uninstall` need a store folder they can write to.
- **Proposals and handoffs have stricter rules**, see "Changed". A script that ratifies its own proposal or accepts another agent's handoff now stops with exit code 2.
- **`parley release <file>` gives up only that file.** Before, it ended every claim of yours that overlapped it. Name the whole claim, its id, or use `--all` to end it.
- **A claim that has to wait for a pool now ends with exit code 5** instead of 0, so `parley claim … && job` no longer starts the job too early. With `--strict` it isn't queued and ends with 3.

### Added

- Releases for macOS (Apple silicon) and Linux (x86_64), and an installer that checks each download. The Linux program doesn't depend on the distribution's C library.
- A dashboard tab for holds and shared resource pools.
- `SECURITY.md`, this changelog, and forms for issues.

### Changed

- A proposal is settled only when an agent other than its author agrees and no objection is open. After an escalation a person decides. A person can always settle it.
- An agent that accepts a handoff addressed to another agent has to say so with `--force --reason`. The sender and the addressee get a message.
- `parley handoff accept` prints the summary, open points, risks, files and reported commands.
- The dashboard asks before it settles a proposal, accepts or dismisses a handoff, or clears a hold.
- A free slot of a resource pool is held for the first agent in the queue for 5 minutes, then for the next. Before, whoever claimed first got it. This needs the new version for every agent that uses the pool.
- `parley release` also takes claim ids. Over MCP, `release` without a target is refused; `release_all` releases everything.
- Claiming a lane that isn't in `[lanes]` gives a warning when the repository defines lanes.
- While an agent waits with `parley wait`, its session and claims don't expire.
- Several Claude Code windows in the same folder count as separate agents.
- A message that starts with names, such as `@ann please look`, goes to those agents. A reply goes to the author of the message it answers. An unknown name is refused.
- Messages to everyone arrive oldest first. What doesn't fit in one brief comes with the next.
- A handoff without a reported test result says "not reported".
- When parley can't write to its store, it says so and stops. It no longer switches to another store.
- When a hook can't run, for example because of a mistake in a settings file, it prints a warning and lets the agent continue.
- Hooks start git less often and are faster.
- The README and the reference pages were rewritten and checked against the program.

### Fixed

- When several agents vote on a proposal or accept a handoff at the same moment, every vote counts and one agent gets the handoff.
- When several agents claim the same thing at the same moment, only one gets it without a conflict, or at all in strict mode.
- `parley with-lock` ends only the claim it took itself, not claims the agent had before.
- parley writes durable records only inside the repository, and `parley init` stops when one of its files is a link that leads out of it.
- Test results sent over MCP in a form parley can't read are refused instead of dropped.
- `parley disable` also silences the hook that runs before an edit.
