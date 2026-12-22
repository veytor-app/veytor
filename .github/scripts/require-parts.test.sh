#!/usr/bin/env bash
# Tests require-parts.sh, and that each final job of ci.yml keeps its required check's name, runs
# whatever its parts concluded, and asks require-parts.sh about them.
set -euo pipefail

cd "$(dirname "$0")/../.."
failures=0

expect() { # expect <label> <pass|fail> <result...>
  local label=$1 want=$2 got=pass
  shift 2
  bash .github/scripts/require-parts.sh "$@" > /dev/null || got=fail
  [ "$got" = "$want" ] || { echo "FAIL: $label: expected $want, got $got"; failures=$((failures + 1)); }
}

expect "every part succeeded" pass success success
expect "a part failed" fail success failure
expect "a part was cancelled" fail success cancelled
expect "a part was skipped" fail success skipped
expect "a part has no result" fail ""
expect "no part at all" fail

job() { # job <id>: that job's block of ci.yml
  awk -v id="  $1:" '$0 == id { found = 1; print; next } found && /^  [^ #]/ { exit } found' \
    .github/workflows/ci.yml
}

final_job() { # final_job <id> <parts id> <check name>
  local block line
  block=$(job "$1")
  for line in \
    "    name: $3" \
    "    needs: [changes, $2]" \
    "    if: \${{ always() && needs.changes.outputs.code != 'false' }}" \
    "          PARTS_RESULT: \${{ needs.$2.result }}" \
    '        run: bash .github/scripts/require-parts.sh "$PARTS_RESULT"'; do
    grep -qxF -- "$line" <<< "$block" || { echo "FAIL: job $1 lacks: $line"; failures=$((failures + 1)); }
  done
  if grep -q "continue-on-error" <<< "$block$(job "$2")"; then
    echo "FAIL: job $1 or $2 sets continue-on-error"
    failures=$((failures + 1))
  fi
}

final_job rust-ce-check rust-ce-part "Rust Community Edition (--no-default-features)"
final_job rust-ee-check rust-ee-part "Rust Enterprise Edition (--all-features)"
final_job frontend-e2e frontend-e2e-part "Frontend Lint & E2E (Playwright)"

[ "$failures" -eq 0 ] || exit 1
echo "require-parts tests passed"
