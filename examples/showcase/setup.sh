#!/usr/bin/env bash
# Builds the parley showcase: a small task-tracker service ("harbor") with three git
# worktrees, one per agent, all coordinated through one parley store.
#
#   examples/showcase/setup.sh [TARGET_DIR]      (default: ./harbor-demo)
#
# Needs: git, python3, and parley on PATH (`parley setup` already run for your harnesses).
set -euo pipefail

TARGET="${1:-harbor-demo}"
if [ -e "$TARGET" ]; then
  echo "error: $TARGET already exists; remove it or pick another directory" >&2
  exit 1
fi
command -v parley >/dev/null || { echo "error: parley is not on PATH" >&2; exit 1; }

mkdir -p "$TARGET"
cd "$TARGET"
ROOT="$(pwd)"
mkdir harbor && cd harbor
git init -q -b main
mkdir -p harbor web tests docs

cat > harbor/__init__.py <<'EOF'
"""harbor: a tiny task tracker used to demonstrate multi-agent coordination."""
EOF

cat > harbor/models.py <<'EOF'
from __future__ import annotations

from dataclasses import asdict, dataclass


class ValidationError(ValueError):
    """Raised when a request body is not a valid task."""


@dataclass
class Task:
    id: int
    title: str
    done: bool = False

    def to_dict(self) -> dict:
        return asdict(self)


def parse_new_task(payload: dict) -> dict:
    """Validate the body of POST /tasks and return the fields to store."""
    title = payload.get("title")
    if not isinstance(title, str) or not title.strip():
        raise ValidationError("title must be a non-empty string")
    return {"title": title.strip()}
EOF

cat > harbor/store.py <<'EOF'
from __future__ import annotations

import threading

from .models import Task


class TaskStore:
    """In-memory task storage. One instance per server."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._tasks: dict[int, Task] = {}
        self._next_id = 1

    def add(self, **fields) -> Task:
        with self._lock:
            task = Task(id=self._next_id, **fields)
            self._tasks[task.id] = task
            self._next_id += 1
            return task

    def all(self) -> list[Task]:
        with self._lock:
            return list(self._tasks.values())

    def set_done(self, task_id: int, done: bool) -> Task | None:
        with self._lock:
            task = self._tasks.get(task_id)
            if task is not None:
                task.done = done
            return task
EOF

cat > harbor/api.py <<'EOF'
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from .models import ValidationError, parse_new_task
from .store import TaskStore

DEFAULT_PORT = 8765


def make_handler(store: TaskStore):
    class Handler(BaseHTTPRequestHandler):
        def _send(self, status: int, body) -> None:
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _body(self) -> dict:
            length = int(self.headers.get("Content-Length") or 0)
            raw = self.rfile.read(length) if length else b"{}"
            try:
                parsed = json.loads(raw)
            except json.JSONDecodeError as exc:
                raise ValidationError("body must be JSON") from exc
            if not isinstance(parsed, dict):
                raise ValidationError("body must be a JSON object")
            return parsed

        def do_GET(self) -> None:
            if self.path == "/tasks":
                self._send(200, [t.to_dict() for t in store.all()])
            else:
                self._send(404, {"error": "not found"})

        def do_POST(self) -> None:
            if self.path != "/tasks":
                self._send(404, {"error": "not found"})
                return
            try:
                fields = parse_new_task(self._body())
            except ValidationError as exc:
                self._send(400, {"error": str(exc)})
                return
            self._send(201, store.add(**fields).to_dict())

        def do_PATCH(self) -> None:
            parts = self.path.strip("/").split("/")
            if len(parts) != 2 or parts[0] != "tasks" or not parts[1].isdigit():
                self._send(404, {"error": "not found"})
                return
            try:
                body = self._body()
            except ValidationError as exc:
                self._send(400, {"error": str(exc)})
                return
            task = store.set_done(int(parts[1]), bool(body.get("done")))
            if task is None:
                self._send(404, {"error": "no such task"})
            else:
                self._send(200, task.to_dict())

        def log_message(self, *args) -> None:  # keep test output quiet
            pass

    return Handler


def serve(port: int = DEFAULT_PORT) -> ThreadingHTTPServer:
    return ThreadingHTTPServer(("127.0.0.1", port), make_handler(TaskStore()))


if __name__ == "__main__":
    server = serve()
    print(f"harbor listening on http://127.0.0.1:{DEFAULT_PORT}")
    server.serve_forever()
EOF

cat > tests/__init__.py <<'EOF'
EOF

cat > tests/test_api.py <<'EOF'
"""End-to-end tests. They start the real server on the fixed port 8765, so only one
test run can be active on a machine at a time."""
import json
import threading
import unittest
import urllib.error
import urllib.request

from harbor.api import DEFAULT_PORT, serve

BASE = f"http://127.0.0.1:{DEFAULT_PORT}"


def call(method: str, path: str, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, json.loads(resp.read())
    except urllib.error.HTTPError as err:
        return err.code, json.loads(err.read())


class ApiTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = serve()
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def test_create_and_list(self):
        status, task = call("POST", "/tasks", {"title": "Paint the hull"})
        self.assertEqual(status, 201)
        self.assertEqual(task["title"], "Paint the hull")
        self.assertFalse(task["done"])
        status, tasks = call("GET", "/tasks")
        self.assertEqual(status, 200)
        self.assertIn(task, tasks)

    def test_rejects_empty_title(self):
        status, body = call("POST", "/tasks", {"title": "  "})
        self.assertEqual(status, 400)
        self.assertIn("title", body["error"])

    def test_mark_done(self):
        _, task = call("POST", "/tasks", {"title": "Check the moorings"})
        status, updated = call("PATCH", f"/tasks/{task['id']}", {"done": True})
        self.assertEqual(status, 200)
        self.assertTrue(updated["done"])


if __name__ == "__main__":
    unittest.main()
EOF

cat > web/index.html <<'EOF'
<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <title>harbor</title>
    <style>
      body { font: 16px/1.5 system-ui, sans-serif; max-width: 40rem; margin: 3rem auto; }
      li.done { text-decoration: line-through; color: #777; }
    </style>
  </head>
  <body>
    <h1>harbor</h1>
    <ul id="tasks"></ul>
    <script src="app.js"></script>
  </body>
</html>
EOF

cat > web/app.js <<'EOF'
const API = "http://127.0.0.1:8765";

function renderTask(task) {
  const li = document.createElement("li");
  li.textContent = task.title;
  if (task.done) li.classList.add("done");
  return li;
}

async function refresh() {
  const tasks = await (await fetch(`${API}/tasks`)).json();
  const list = document.getElementById("tasks");
  list.replaceChildren(...tasks.map(renderTask));
}

refresh();
EOF

cat > docs/API.md <<'EOF'
# harbor API

Base URL: `http://127.0.0.1:8765`

## Task object

| Field | Type | Notes |
|---|---|---|
| `id` | integer | Assigned by the server |
| `title` | string | Required, non-empty |
| `done` | boolean | Defaults to `false` |

## Endpoints

| Method | Path | Body | Result |
|---|---|---|---|
| GET | `/tasks` | none | `200` with a list of tasks |
| POST | `/tasks` | `{"title": "..."}` | `201` with the new task, `400` when invalid |
| PATCH | `/tasks/<id>` | `{"done": true}` | `200` with the task, `404` when unknown |

## Web UI

`web/index.html` lists the tasks returned by `GET /tasks`.
EOF

cat > README.md <<'EOF'
# harbor

A tiny task tracker: a Python standard-library HTTP API (`harbor/`), a static web page
(`web/`) and end-to-end tests (`tests/`).

    python3 -m harbor.api            # serve on http://127.0.0.1:8765
    python3 -m unittest -q           # run the tests (they bind port 8765)
EOF

cat > .gitignore <<'EOF'
__pycache__/
EOF

git add -A
git config user.name "harbor demo"
git config user.email "demo@example.invalid"
git commit -q -m "harbor: task tracker baseline"
# A placeholder remote gives the parley project a readable name (harbor-xxxxxxxx).
git remote add origin https://example.invalid/demo/harbor.git

# One worktree per agent, so no agent sees another's uncommitted edits.
git worktree add -q -b web ../harbor-web
git worktree add -q -b qa ../harbor-qa

# Coordination: one parley store for all three worktrees, plus the rule every agent must know.
parley enable >/dev/null
parley --agent human --harness human fact tests.port_lock \
  "The test suite binds port 8765, so only one run may be active at a time. Run it as: parley with-lock resource:test-port -- python3 -m unittest -q" \
  --pinned --evidence-kind inspection >/dev/null
parley --agent human --harness human leave >/dev/null 2>&1 || true

cat <<EOF

Showcase ready in $ROOT

  $ROOT/harbor        branch main   -> API agent
  $ROOT/harbor-web    branch web    -> Web agent
  $ROOT/harbor-qa     branch qa     -> QA agent

Next: open four terminals and follow examples/showcase/README.md
(three agents with the prompts in that file, and \`parley watch\` in the fourth).
EOF
