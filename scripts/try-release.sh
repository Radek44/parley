#!/bin/sh
# usage: try-release.sh <folder with parley-*.tar.gz and SHA256SUMS.txt>
#
# Installs parley from finished release files the way a new user does, with the real
# installer and an empty home folder, then uses it once. Only `curl` is a stand-in, so it
# needs no network and runs in bare containers.
set -eu

files="$(cd "$1" && pwd)"
scripts="$(cd "$(dirname "$0")" && pwd)"
tag="$(sh "${scripts}/release-tag.sh")"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "${work}/home" "${work}/tools" "${work}/project"

cat >"${work}/tools/curl" <<EOF
#!/bin/sh
out=/dev/stdout
while [ \$# -gt 0 ]; do
  case "\$1" in
    -o) out="\$2"; shift ;;
    http*) url="\$1" ;;
  esac
  shift
done
case "\$url" in
  */releases/latest) echo '{"tag_name": "${tag}"}' ;;
  *) cat "${files}/\${url##*/}" >"\$out" ;;
esac
EOF
chmod 755 "${work}/tools/curl"

# Settings of the person or agent that runs this must not leak into the trial.
unset PARLEY_VERSION PARLEY_INSTALL_DIR PARLEY_REPO PARLEY_DIR PARLEY_HOME PARLEY_PROJECT
unset PARLEY_AGENT_ID PARLEY_HARNESS CLAUDECODE CLAUDE_CODE_ENTRYPOINT CLAUDE_CODE_SESSION_ID CLAUDE_PID
HOME="${work}/home"
PATH="${work}/tools:${PATH}"
export HOME PATH

sh "${scripts}/install.sh"
parley="${HOME}/.local/bin/parley"

if [ -z "$(find "$parley" -user "$(id -u)")" ]; then
  echo "error: the installed program belongs to someone else" >&2
  ls -l "$parley" >&2
  exit 1
fi

version="$("$parley" --version)"
case "$version" in
  "parley ${tag#v} ("*) ;;
  *)
    echo "error: expected parley ${tag#v}, got ${version}" >&2
    exit 1
    ;;
esac

cd "${work}/project"
if command -v git >/dev/null 2>&1; then git init -q; fi
"$parley" init
PARLEY_AGENT_ID=first "$parley" claim --strict "src/**" --intent "Try the release"
if PARLEY_AGENT_ID=second "$parley" claim --strict "src/**" --intent "Too late"; then
  echo "error: a second agent got a claim that is already held" >&2
  exit 1
fi
"$parley" status
echo "ok: ${tag} installs and works here"
