---
id: 01M8X2CYVGZYENCGJXQ84QVF53
key: ci.green_gate
scope: []
doc_refs: []
pinned: true
author: antigravity-parley
created_at: 2026-12-03T04:25:30Z
supersedes: null
evidence: null
---
Every PR must pass cargo fmt --all -- --check, cargo clippy --offline --all-targets -- -D warnings, and cargo test --offline.
