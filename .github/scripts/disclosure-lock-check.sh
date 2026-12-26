#!/usr/bin/env bash
# A published e-signature disclosure version never changes (offers spec §6.4): every line of every
# esign_disclosure.lock of the base commit is still there, unchanged, and no lock file lists a
# version and locale twice. New lines and new lock files are allowed. The Rust test of the packs
# ties the lines to the texts; alone it passes when a text and its line change together.
# Run from the repository root: bash .github/scripts/disclosure-lock-check.sh <base commit>
set -euo pipefail

base="${1:?usage: disclosure-lock-check.sh <base commit>}"
# Fails closed on a base that is not there.
git rev-parse --verify --quiet "$base^{commit}" >/dev/null || {
  echo "base commit not found: $base"
  exit 1
}
files="$(git ls-tree -r --name-only "$base")"
failures=0

lines() {
  grep -v -e '^#' -e '^$' || true
}

while IFS= read -r lock; do
  [ -n "$lock" ] || continue
  if [ ! -f "$lock" ]; then
    echo "removed lock file: $lock"
    failures=1
    continue
  fi
  published="$(git show "$base:$lock" | lines)"
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    if ! grep -qxF -- "$line" "$lock"; then
      echo "$lock: a published line changed or went: $line"
      failures=1
    fi
  done <<<"$published"
done < <(grep '/esign_disclosure\.lock$' <<<"$files" || true)

# The Rust test keeps the last line of a version and locale, so a second one would replace it.
while IFS= read -r lock; do
  twice="$(lines <"$lock" | cut -f1,2 | sort | uniq -d)"
  if [ -n "$twice" ]; then
    echo "$lock: a version and locale listed twice: $twice"
    failures=1
  fi
done < <(find . -name esign_disclosure.lock -not -path './target/*' -not -path '*/node_modules/*')

if [ "$failures" -ne 0 ]; then
  echo "A published disclosure version never changes: new wording is a new version."
  exit 1
fi
echo "every published disclosure line is unchanged"
