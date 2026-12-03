# Contributing to Parley

Thank you for your interest in contributing to Parley!

## Development Setup

1. Install the Rust toolchain (`cargo`, `rustc`, `rustfmt`, `clippy`).
2. Clone the repository and build:
   ```sh
   cargo build
   ```
3. Run the test suite and linter before opening a pull request:
   ```sh
   cargo fmt --all -- --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```

## Workflow

1. Create a feature branch from `main` (for example, `feat/my-change` or `fix/my-bug`).
2. Use [Conventional Commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`).
3. Include unit or integration tests for new coordination rules, CLI flags, or MCP handlers.
4. Keep documentation (`README.md`, `docs/PROTOCOL.md`, `docs/ARCHITECTURE.md`) aligned with behavior changes.
5. Open a pull request against `main`.

## Reporting Issues

Please include:
- Your OS, Rust version, and agent harness (Claude Code, Codex, Antigravity, Cursor, etc.).
- Steps to reproduce or relevant output from `parley doctor` / `parley status`.
