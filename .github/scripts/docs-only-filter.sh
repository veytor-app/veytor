#!/usr/bin/env bash
# Reads changed paths (one per line, as `git diff --name-only` prints them) on stdin and prints
# `false` only when every path is documentation that CI does not build or test:
#   - anything under docs/
#   - a *.md file at the repository root (README.md, GLOSSARY.md, ...)
# The exceptions are the files under docs/ that a test or a CI script reads: they are code.
# Any other path prints `true`, and so does an empty list, so the classification fails closed.
# Markdown under crates/ is compiled into the binaries, and .github/ is CI itself: both are code.
# Paths that git quotes (unusual characters) start with `"` and therefore count as code.
set -euo pipefail

seen=0
while IFS= read -r path || [ -n "$path" ]; do
  [ -n "$path" ] || continue
  seen=1
  case "$path" in
    docs/deployment/database.md|docs/deployment/messaging.md) echo true; exit 0 ;;
    docs/?*) ;;
    */*) echo true; exit 0 ;;
    *.md) ;;
    *) echo true; exit 0 ;;
  esac
done

if [ "$seen" -eq 1 ]; then
  echo false
else
  echo true
fi
