#!/usr/bin/env bash
# The verdict of a final CI job: passes only when every given `needs.<job>.result` is exactly
# `success`. A failed, cancelled, skipped or missing result fails.
set -euo pipefail

[ $# -gt 0 ] || { echo "require-parts: no result given"; exit 1; }
for result in "$@"; do
  [ "$result" = success ] || { echo "require-parts: a part concluded '$result'"; exit 1; }
done
echo "require-parts: every part succeeded"
