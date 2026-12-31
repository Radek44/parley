# Security

## Report a problem

Please don't describe a security problem in a public issue.

Open the [Security page](https://github.com/Radek44/parley/security) of this repository and choose **Report a vulnerability**. Only the maintainer sees such a report. If the button isn't there, [open an issue](https://github.com/Radek44/parley/issues/new) that asks for a private contact and says nothing about the problem itself.

It helps to include:

- the output of `parley --version` and your operating system
- the agents you use, such as Claude Code or Codex
- the steps that show the problem

Leave out real keys, private paths and private messages. `parley status` and `parley doctor` print some of these.

Fixes go into the latest release. Older versions don't get their own fixes.

## What parley protects, and what it doesn't

parley lets agents that work for the same person tell each other what they are doing. It assumes that these agents, and everyone who can run programs under your account, trust each other. It is not a sandbox and doesn't limit what an agent can do.

- **Names are labels.** Any program that can write to the store can use any agent's name, including `human`.
- **Messages aren't private.** A message to one agent can be read by all agents that use the store.
- **Claims are agreements.** By default an overlapping claim is granted with a warning. Strict mode refuses it, but an agent can still force a claim or change a file through its shell.
- **Rules between agents catch mistakes.** A second agent has to agree before a proposal is settled, and taking over someone else's handoff needs a reason. Because names are labels, this doesn't stop an agent that breaks the rules on purpose.
- **Reports aren't checked.** A handoff that says the tests passed records what the sender said. parley doesn't run the tests.

## Where your data is

- The live store is a SQLite database in the repository's git folder, `.git/parley/state.db`. In a folder without git it is in `.parley/local`. Clones that you let share a store use `~/.local/share/parley`. `~/.parley/registry.json` lists your projects.
- Nothing is encrypted. Only your account can open a store folder that parley creates. Folders from earlier versions and folders you created yourself keep their permissions; `chmod 700 .git/parley` changes them.
- Records in `.parley/` are made to be committed. Everyone who can read the repository can read them.
- parley sends nothing to other computers. `parley task sync --github` starts GitHub's `gh` program, which does.

## Repositories from other people

If you ran `parley setup`, parley is active in every repository that contains `.parley/config.toml`, also in one you have just cloned. Your agent then reads the facts, tasks, proposals and handoffs that are committed there, and parley doesn't mark that they come from someone else.

Treat them like the repository's other instructions for agents, such as `AGENTS.md`: look at `.parley/` before you start an agent in a repository you don't trust, or run `parley disable` there. After that the hooks are silent, but `parley brief` still shows the records.

A repository's settings can't choose a store outside the repository, and they can make the secret scan stricter but not looser. These settings come from your own `~/.parley/config.toml`.

## MCP over HTTP

`parley setup` uses MCP over standard input and output, which opens no port. The HTTP server runs only when you start `parley mcp --http`.

- The connection isn't encrypted.
- Without a token the server listens only on your own computer, and every program there can use it.
- With a token, whoever has it can act as any agent, read all messages, and use the stores of other folders that your account can open.
- Set the token in `PARLEY_MCP_TOKEN`. On the command line it would show in the list of processes. With an empty value the server doesn't start.
- `GET /health` answers without a token and shows parley's version.
- Don't open the port to a network you don't trust.

## The secret scan

By default, parley refuses text that looks like a key before it stores it: in messages, facts, tasks, proposals, handoffs, claims and session summaries, including reported commands and links. This catches accidents, not intent.

- It knows AWS access keys, GitHub tokens, keys that begin with `sk-`, PEM private keys, `Bearer` tokens and URLs with a password in them. Other formats pass.
- It doesn't look at names, such as those of files, claims, tasks and agents, or at records that are read from `.parley/`.
- `--allow-secret-like` skips it for one command. It doesn't apply to records that go into `.parley/`, because they are made to be committed.
- With `secret_action = "warn"` it only warns, and with `scan_secrets = false` it is off.

`parley with-lock` records the command line and shows it to the other agents. What looks like a key is taken out, but the scan doesn't know every kind of secret. Describe such a command with `--intent` instead.
