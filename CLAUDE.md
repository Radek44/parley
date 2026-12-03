<!-- parley:start -->
## Multi-Agent Coordination (`parley`)
- Before exploring the repo or editing files, call `parley_brief` (or run `parley brief --format md`).
- Before editing files or running exclusive gates, acquire a claim via `parley_claim` (supports paths, `lane:<slug>`, and `resource:<slug>`).
- Record critical safety rules with `parley_fact` (`pinned: true`), cross-lane asks with `parley_task` (`kind: "request"`), and contested decisions with `parley_propose`.
- Before ending or handing off work, emit `parley_handoff` and call `parley_leave`.
<!-- parley:end -->
