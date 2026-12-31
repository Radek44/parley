# Contributing to parley

Thank you for helping. For anything larger than a small fix, please open an issue first, so that we can agree on the direction.

## Build and test

You need git, a C compiler and a current stable [Rust toolchain](https://rustup.rs) with `rustfmt` and `clippy`.

```sh
cargo build
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

**Try your build without touching your own setup.** `setup` changes files in your home folder, and other commands add to `~/.parley`. Give your build another home folder, and use a new, empty repository:

```sh
export PARLEY_BUILD="$PWD/target/debug/parley"
export TRY="$(mktemp -d)"
git init "$TRY/repo"
cd "$TRY/repo"
HOME="$TRY" "$PARLEY_BUILD" init
HOME="$TRY" "$PARLEY_BUILD" doctor
```

This repository uses parley itself. `AGENTS.md`, `CLAUDE.md`, `.mcp.json` and `.claude/settings.json` contain its entries. If you don't have parley installed, you can ignore them and any message that the command `parley` is missing.

## Send a change

1. Create a branch from `main`, for example `fix/my-bug`.
2. Add a test for new behavior.
3. Update the docs if behavior changes: `README.md`, `docs/PROTOCOL.md`, `docs/HARNESS_INTEGRATION.md` or `docs/ARCHITECTURE.md`, and `CHANGELOG.md` under "Unreleased".
4. Write commit messages as [Conventional Commits](https://www.conventionalcommits.org/), such as `fix: ...` or `docs: ...`.
5. Open a pull request against `main`. The checks have to pass on Linux and macOS.

## Report a problem

Use the [issue forms](https://github.com/Radek44/parley/issues/new/choose). Issues are public: `parley doctor`, `parley status` and `parley log` can print private paths and messages, so remove those first.

For security problems, see [SECURITY.md](SECURITY.md).
