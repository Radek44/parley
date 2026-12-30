#!/bin/sh
# Prints the release tag that belongs to the version in Cargo.toml, for example v1.2.3.
# With a tag as argument, it stops when that tag is a different one.
set -eu

cd "$(dirname "$0")/.."
version="$(awk -F '"' '/^\[/ { section = $0 } section == "[package]" && /^version *=/ { print $2; exit }' Cargo.toml)"
if [ -z "$version" ]; then
  echo "error: no version found in Cargo.toml" >&2
  exit 1
fi

if [ $# -gt 0 ] && [ "$1" != "v${version}" ]; then
  echo "error: the tag is '$1', but the version in Cargo.toml needs v${version}" >&2
  exit 1
fi
echo "v${version}"
