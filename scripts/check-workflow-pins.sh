#!/usr/bin/env bash
# Fails if a workflow runs third-party code that can change without a commit in this repository:
#   - every action must be pinned to a full commit hash (tags and branches can be moved);
#   - every `cargo install` and `npm install` must name an exact version;
#   - every tool of `taiki-e/install-action` must name an exact version.
set -euo pipefail

dir="${1:-$(cd "$(dirname "$0")/.." && pwd)/.github/workflows}"
shopt -s nullglob
files=("$dir"/*.yml "$dir"/*.yaml)
if [ "${#files[@]}" -eq 0 ]; then
  echo "No workflows found in $dir" >&2
  exit 1
fi

version='@[0-9]+[.][0-9]+[.][0-9]+'

unpinned="$(grep -HnE '^[[:space:]]*(-[[:space:]]+)?uses:' "${files[@]}" \
  | grep -vE 'uses:[[:space:]]+(\./|[^@[:space:]]+@[0-9a-f]{40}([[:space:]]|$))' || true)"

# One match per command, so that a pinned command does not hide another one on the same line.
unversioned="$(grep -HnoE '(cargo|npm)( [-+][^ ]+( [^-&|; ][^ ]*)?)* (b?install|i|add)([^A-Za-z0-9_-][^&|;]*|$)' "${files[@]}" \
  | grep -vE "(cargo install( --locked)?( [a-z0-9_-]+${version})+|npm (install|i|add)( -g| --global)?( [@a-z0-9._/-]+${version})+)[[:space:]]*\$" || true)"

# Look at whole steps, because `tool:` is an input name that other actions use too.
unversioned_tools="$(awk -v version="$version" '
  function check() {
    if (action && !(tools == 1 && pinned)) print action
    action = ""; tools = 0; pinned = 0
  }
  FNR == 1 || /^[[:space:]]*steps:/ { check(); indent = -1 }
  /^[[:space:]]*-[[:space:]]/ {
    match($0, /^[[:space:]]*/)
    if (indent < 0 || RLENGTH <= indent) { check(); indent = RLENGTH }
  }
  /uses:[[:space:]]+taiki-e\/install-action@/ { action = FILENAME ":" FNR ": taiki-e/install-action needs \"tool: <name>@<version>\"" }
  /^[[:space:]]*(-[[:space:]]+)?tool:/ {
    tools++
    pinned = ($0 ~ ("tool:[[:space:]]+[a-z0-9_-]+" version "(,[a-z0-9_-]+" version ")*[[:space:]]*(#.*)?$"))
  }
  END { check() }
' "${files[@]}")"

if [ -n "$unpinned$unversioned$unversioned_tools" ]; then
  printf '%s\n' "Not pinned:" "$unpinned" "$unversioned" "$unversioned_tools" | grep -v '^$' >&2
  exit 1
fi
echo "All workflow actions and tools are pinned."
