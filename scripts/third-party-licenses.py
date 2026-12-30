#!/usr/bin/env python3
"""Prints the licence notices of everything that ends up in a parley binary.

usage: third-party-licenses.py <target> [<name>=<notice file> ...]

Covers the crates compiled in for <target>, Rust's standard library, and any extra notice
files named on the command line. Stops when a crate comes without a licence file.
"""

import html.parser
import json
import pathlib
import re
import subprocess
import sys

LICENSE_FILE = re.compile(r"(licen[sc]e|unlicense|copying|copyright|notice)", re.IGNORECASE)
# Shipped inside a crate, but not compiled into parley.
NOT_COMPILED = {("libsqlite3-sys", "sqlcipher")}
RULE = "=" * 80


def run(*command):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout


def compiled_packages(target):
    """The packages reachable from parley through normal (not build or test) dependencies."""
    meta = json.loads(
        run("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target)
    )
    packages = {package["id"]: package for package in meta["packages"]}
    nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]
    seen, todo = set(), [root]
    while todo:
        package_id = todo.pop()
        if package_id in seen:
            continue
        seen.add(package_id)
        for dep in nodes[package_id]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    seen.discard(root)
    return sorted((packages[i] for i in seen), key=lambda p: (p["name"], p["version"]))


def read(path):
    return path.read_text(encoding="utf-8", errors="replace").strip()


def license_texts(package):
    folder = pathlib.Path(package["manifest_path"]).parent
    paths = set()
    if package["license_file"]:
        paths.add(folder / package["license_file"])
    # Some crates keep the notice for a part of their code next to that part.
    for path in folder.rglob("*"):
        inside = path.relative_to(folder)
        if (package["name"], inside.parts[0]) in NOT_COMPILED or path.suffix == ".rs":
            continue
        if any(LICENSE_FILE.match(part) for part in inside.parts):
            paths.add(path)
    return [read(path) for path in sorted(paths) if path.is_file()]


class PlainText(html.parser.HTMLParser):
    def __init__(self):
        super().__init__()
        self.parts = []
        self.hidden = 0

    def handle_starttag(self, tag, attrs):
        self.hidden += tag in ("title", "style", "script")

    def handle_endtag(self, tag):
        self.hidden -= tag in ("title", "style", "script")

    def handle_data(self, data):
        if not self.hidden:
            self.parts.append(data)


def standard_library_notice():
    sysroot = pathlib.Path(run("rustc", "--print", "sysroot").strip())
    parser = PlainText()
    parser.feed(read(sysroot / "share/doc/rust/COPYRIGHT-library.html"))
    parser.close()
    return re.sub(r"\n\s*\n\s*\n+", "\n\n", "".join(parser.parts)).strip()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    target, extras = sys.argv[1], sys.argv[2:]

    sections, missing = {}, []
    for package in compiled_packages(target):
        label = f"{package['name']} {package['version']} ({package['license'] or 'see below'})"
        texts = license_texts(package)
        if not texts:
            missing.append(label)
        for text in texts:
            sections.setdefault(text, []).append(label)
    if missing:
        sys.exit("error: no licence file found for: " + ", ".join(missing))

    for extra in extras:
        name, _, path = extra.partition("=")
        sections.setdefault(read(pathlib.Path(path)), []).append(name)
    sections.setdefault(standard_library_notice(), []).append("Rust standard library")
    if "" in sections:
        sys.exit("error: empty licence file for: " + ", ".join(sections[""]))

    print("parley is made with the software listed here. Each notice names what it applies to.")
    for text, labels in sections.items():
        print(f"\n{RULE}\n" + "\n".join(dict.fromkeys(labels)) + f"\n{RULE}\n\n{text}")


if __name__ == "__main__":
    main()
