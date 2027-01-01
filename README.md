<p align="center">
  <img src="assets/parley-logo.png" alt="parley logo" width="140" height="140" />
</p>

# parley

**Lets the AI coding agents in your repository see what the others are doing.**

When several agents work on the same code, they don't know about each other. Two of them rewrite the same file, run the test suite at the same moment, or decide the same question differently.

parley gives them a shared notebook. Before an agent edits, it says which files it is working on. It can ask another agent a question, record a decision, and hand over unfinished work. The next agent reads all of that in one short summary instead of working it out again.

It is one program for macOS and Linux, with a command line, an [MCP](https://modelcontextprotocol.io) server and a terminal dashboard. The notes are kept in a SQLite file in your repository's `.git` folder, so all git worktrees of that repository share them. There is no account, no cloud service and no background process, and parley doesn't call an AI model.

`parley setup` connects Claude Code, Codex, Cursor and Antigravity. Any other MCP client can run `parley mcp`, and any agent with a shell can use the commands.

## What it looks like

Ann claims a folder. Ben then claims a file in it, and both are told:

```text
$ parley --agent ben claim "src/auth/jwt.rs" --intent "Fix token expiry"
Claim `01MB5CYTN43QVE2P0MBTXRQDJV` [exclusive] acquired for `src/auth/jwt.rs`
Conflicts:
- ann (exclusive, active): `src/auth/**`
```

Ben still gets the claim. **By default a claim is a warning, not a lock.** You can [make parley refuse overlaps](#refuse-overlapping-claims) instead.

## Install

With the installer, on a Mac with Apple silicon or on Linux with an x86_64 processor:

```bash
curl -fsSL https://raw.githubusercontent.com/Radek44/parley/main/scripts/install.sh | sh
~/.local/bin/parley setup
```

It downloads the latest release from GitHub, checks it against the release's checksums and puts the program in `~/.local/bin`. If that folder is not on your `PATH`, it prints the line to add. If GitHub has no release yet, it installs nothing and shows how to build from source.

From source, on any other Mac or Linux system, with git, a C compiler and a current [Rust toolchain](https://rustup.rs):

```bash
cargo install --git https://github.com/Radek44/parley --locked
parley setup
```

Here `setup` also copies the program to `~/.local/bin` and connects your agents to that copy. Add `--no-install-bin` to use the one that cargo installed.

On Windows, use parley inside WSL (Windows Subsystem for Linux).

**What `setup` changes.** It adds parley's MCP server and a few lines of instructions to the settings of the agents it finds in your home folder, and hooks to Claude Code. If it finds none, it prepares Antigravity, Codex and Claude Code. To see the list of changes without making them, run `parley setup --dry-run`. Restart open agent sessions afterwards.

## First steps

Go to a git repository and switch parley on for it:

```bash
parley init
parley doctor
```

`init` adds a short block of instructions to `AGENTS.md` and an entry to `.mcp.json`. Commit both if your team uses parley too. If you want no files in the repository, run `parley enable` instead.

From now on your agents use parley themselves, so you don't have to type the commands below. To see how it works, play two agents by hand. `--agent` says who is speaking:

```bash
parley --agent ann claim "src/auth/**" --intent "Rotate refresh tokens"
parley --agent ben claim "src/auth/jwt.rs" --intent "Fix token expiry"
parley --agent ben msg "@ann I need src/auth/jwt.rs for a fix. Please stay out of it."
```

Ann's next brief shows the overlap and Ben's message:

```bash
parley --agent ann brief
```

Ann gives up the folder. Ben records a decision, runs a command that must not run twice at the same time, hands over and leaves:

```bash
parley --agent ann release "src/auth/**"
parley --agent ben fact auth.ttl "Access tokens expire after 15 minutes" --pinned
parley --agent ben with-lock resource:test-suite -- echo "your test command goes here"
parley --agent ben handoff create --to @ann --summary "Token expiry fixed" --verified-cmd "cargo test" --verified-exit 0 --remaining "Update the docs"
parley --agent ben leave
parley --agent ann brief
```

The last brief has the decision and the handoff, with what is left to do. The test result in a handoff is what the sender reports. parley records it and doesn't run the command.

[examples/showcase](examples/showcase/README.md) has the same idea with three real agents.

## Working with it

### What agents can record

| | What it is for |
|---|---|
| **Claim** | "I'm working on this": files, a named area of the code (`lane:`), or something shared such as a test port (`resource:`). It ends when the agent releases it or leaves, or about half an hour after the agent's last sign of life. |
| **Message** | A note or question for one agent (`@ann`), a topic (`#auth`) or everyone. |
| **Fact** | A decision or rule under a name. Recording the same name again replaces it. Pinned facts are in every full brief. |
| **Proposal** | A question the agents vote on. It is settled, and becomes a fact, when a second agent agrees and nobody objects, or when you decide it in the dashboard. |
| **Task** | A piece of work with an owner and a status. `parley board` shows them. |
| **Handoff** | What was done, what was tested and what is left, for the next agent. |

### Use it yourself

Add `--agent human` when you type a command next to a running agent. Without it, when Claude Code, Codex or another known agent is the only one active in that folder, parley takes your command for one of that agent's.

```bash
parley --agent human task add --id T-1 --title "Update the auth docs" --owner ann
parley --agent human msg "@ann T-1 is yours"
parley board
parley status
```

`parley watch` is a live dashboard. Keys `1` to `7` switch between overview, board, actions, chat, proposals, activity and holds. `m` writes a message, `a` settles a proposal on tab 5 after you confirm it, and `q` quits.

```bash
parley watch
```

### Refuse overlapping claims

Put this in `.parley/config.toml` in your repository. If the file already has a `[claims]` section, change the value there:

```toml
[claims]
enforcement = "strict"
```

parley then refuses a claim that overlaps with another agent's, unless the agent forces it and gives a reason. In Claude Code, the hook that `parley setup` installs also refuses edits to files that another agent has claimed, and edits it can't check because of an error. If parley is missing or crashes, edits go through unless you [ask Claude Code to refuse them](docs/HARNESS_INTEGRATION.md#when-the-edit-hook-fails). For a single claim, `--strict` does the same.

### Keep records in git

The notebook is local to your computer. Facts, tasks, proposals and handoffs can also be saved as Markdown files in `.parley/`, which you commit like any other file:

```bash
parley init --durable
parley --agent ann fact api.dates "Dates are sent as YYYY-MM-DD" --durable
```

A colleague's parley reads them from the clone.

### Allow parley in Codex's sandbox

By default Codex doesn't let shell commands write to `.git`, where parley's store is. `parley` commands in Codex's shell, `parley with-lock` included, then stop with an error. To allow that one folder, add its full path to `~/.codex/config.toml`:

```toml
[sandbox_workspace_write]
writable_roots = ["/path/to/repo/.git/parley"]
```

## What parley doesn't do

- **It doesn't lock files.** Claims warn by default. In strict mode parley refuses overlapping claims, and Claude Code's edit tools are stopped. Changes made through a shell command are never checked.
- **It doesn't start or wake agents.** A message waits until the other agent looks. An agent that has finished its turn stays idle until you prompt it.
- **It works on one computer.** The store isn't synchronized with other machines. Only the files in `.parley/` travel, through git.
- **Only Claude Code gets automatic hooks:** a brief at the start, a warning before an edit, new messages during a turn and a last check before it stops. Codex, Cursor and Antigravity get the MCP server and written instructions, and it is up to the agent to follow them.
- **It isn't a security boundary.** Agent names are labels, and every agent can read all messages. See [SECURITY.md](SECURITY.md).
- **It doesn't merge code.** Two agents in different worktrees can still end up with a merge conflict.

parley keeps a count of the tokens it uses in the same local store. It uses the network only when you start one of two commands: `parley task sync --github` runs GitHub's `gh` program, and `parley mcp --http` lets MCP clients connect over HTTP.

## Remove it

The first command removes what `init` added to this repository, the second what `setup` added to your agents:

```bash
parley init --uninstall
parley setup --uninstall
rm ~/.local/bin/parley
```

The notes stay in `.git/parley`, and committed records stay in `.parley/`. To delete both, use `parley init --uninstall --purge`. If you built parley with cargo, also run `cargo uninstall parley`. To only pause parley in a repository, run `parley disable`.

## More

- [Command and MCP reference](docs/PROTOCOL.md): commands, settings, file formats, MCP over HTTP
- [Connecting agents](docs/HARNESS_INTEGRATION.md): what is set up for each agent, hooks, agent names, git check
- [How it works](docs/ARCHITECTURE.md): storage, claims and leases, how a brief is put together
- [Changelog](CHANGELOG.md)
- [Contributing](CONTRIBUTING.md) and [reporting a security problem](SECURITY.md)

parley is available under the [MIT license](LICENSE).
