---
id: 01M8X2CYXJDPG0SJM1FD31V5MK
key: macos.atomic_bin_install
scope: []
doc_refs: []
pinned: true
author: antigravity-parley
created_at: 2026-12-03T04:25:30Z
supersedes: null
evidence: null
---
parley setup must install binaries via temp file + atomic rename (never in-place fs::copy) to avoid macOS arm64 codesign SIGKILL.
