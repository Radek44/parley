# Changelog

This file lists what changes for people who use parley. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## 0.8.1 - 2027-01-01

### Before you upgrade

- **`parley release <file>` gives up only that file.** Before, it ended every claim of yours that overlapped it. Name the whole claim, its id, or use `--all` to end it.
- **A claim that has to wait for a pool now ends with exit code 5** instead of 0, so `parley claim … && job` no longer starts the job too early. With `--strict` it isn't queued and ends with 3.
- **Run `parley init --hooks` again** in repositories that use it, and `parley setup` once. Otherwise the older hooks and the older git check stay as they are. `parley doctor` tells you.
- **Folders of existing stores keep their permissions.** New ones can be opened only by your account. To change an existing one, run `chmod 700 .git/parley` in the repository.
- **`parley mcp --http` doesn't start with an empty token.** Set `PARLEY_MCP_TOKEN` to a value, or unset it.
- **You don't have to update all agents at once.** 0.8.0 and 0.8.1 can share a repository. Until all of them use 0.8.1, an agent with 0.8.0 can take a pool slot that is held for somebody else, doesn't hear about new facts while it works, and ends its whole claim with `parley release <file>`. In `.parley/` it can still replace a record whose name differs only in punctuation. The new git check needs 0.8.1.

### Added

- `parley doctor` shows whether parley is on, the claim mode, the hooks of the repository and of your home folder, and the git check.

### Changed

- A free slot of a resource pool is held for the first agent in the queue for 5 minutes, then for the next. Before, whoever claimed first got it. This needs the new version for every agent that uses the pool.
- `parley release` also takes claim ids. Over MCP, `release` without a target is refused; `release_all` releases everything.
- Claiming a lane that isn't in `[lanes]` gives a warning when the repository defines lanes.
- A decision that another agent records with `parley fact` now also reaches agents that are already working: `parley brief --mode delta` lists it once. Before, only pinned facts did, and others waited for the next full brief.
- While an agent waits with `parley wait`, its session and claims don't expire.
- `parley init --hooks` installs the same Claude Code hooks as `parley setup`. Before, it installed only those for the start and the end of a session. With both, everything still appears once.
- Settings that parley doesn't know, for example because of a typo, give a warning. `parley init --durable` no longer writes `schema_version` and `[sync]`, which had no effect.
- The git check is a block in `.git/hooks/pre-commit`, and your own lines around it stay. When another tool manages the hooks, `parley init --hooks` prints the line to add.
- When you commit files that the only active agent in the folder has claimed, the git check prints a note.
- The secret scan also covers what an agent plans or reports: the intent of a claim, session summaries, reported commands and links. `--allow-secret-like` works there too, and over MCP it is `allow_secret_like`. It doesn't apply to records that go into `.parley/`. Such a record is checked as a whole, and a refused one isn't stored at all.
- `parley with-lock` takes what looks like a key out of the command line it records.
- Over MCP, the answer names parameters that the tool doesn't have, and texts that look like a key when the scan is set to `warn`.

### Fixed

- When another agent claims a file inside your claim, the warning names that file and your claim: "`ben` claimed [src/auth/jwt.rs] while you hold [src/auth/**]". Before, it said that the other agent had claimed your whole folder. The dashboard and the notes about ended claims also name the right path now.
- In strict mode, Claude Code shows you a note when parley couldn't check an edit, for example because a config file is broken. Before, nothing told you. The edit still goes through.
- `parley with-lock` ends only the claim it took itself, not claims the agent had before.
- `parley disable` also silences the git check.
- Records whose names differ only in punctuation, such as `api.dates` and `api-dates`, get separate files in `.parley/`. Before, one replaced the other.
- `parley board` and the `list` commands show committed records in a fresh clone right away.
- `parley mcp --help` doesn't show the value of `PARLEY_MCP_TOKEN`.
- The git check handles file names with spaces, accents and brackets, and files that were renamed.
- The hook that runs before an edit also covers notebooks.
- `parley enable` and `parley init` switch the hooks on in a folder without git too.
- Removing parley's Claude Code hooks leaves other commands in the same entry alone.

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

### Added

- Releases for macOS (Apple silicon) and Linux (x86_64), and an installer that checks each download. The Linux program doesn't depend on the distribution's C library.
- A dashboard tab for holds and shared resource pools.
- `SECURITY.md`, this changelog, and forms for issues.

### Changed

- A proposal is settled only when an agent other than its author agrees and no objection is open. After an escalation a person decides. A person can always settle it.
- An agent that accepts a handoff addressed to another agent has to say so with `--force --reason`. The sender and the addressee get a message.
- `parley handoff accept` prints the summary, open points, risks, files and reported commands.
- The dashboard asks before it settles a proposal, accepts or dismisses a handoff, or clears a hold.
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
- parley writes durable records only inside the repository, and `parley init` stops when one of its files is a link that leads out of it.
- Test results sent over MCP in a form parley can't read are refused instead of dropped.
- `parley disable` also silences the hook that runs before an edit.
