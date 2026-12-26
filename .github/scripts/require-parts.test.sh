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

has_line() { # has_line <job id> <block> <line>
  grep -qxF -- "$3" <<< "$2" || { echo "FAIL: job $1 lacks: $3"; failures=$((failures + 1)); }
}

# No involved job may report success for a failed step.
strict() { # strict <job id> <block>
  if grep -q "continue-on-error" <<< "$2"; then
    echo "FAIL: job $1 sets continue-on-error"
    failures=$((failures + 1))
  fi
}

final_job() { # final_job <id> <check name> <needed job id>:<result variable>...
  local id=$1 name=$2 block pair needed needs="changes" run="        run: bash .github/scripts/require-parts.sh"
  shift 2
  block=$(job "$id")
  strict "$id" "$block"
  for pair in "$@"; do
    needed=${pair%:*}
    [ "$needed" = changes ] || needs="$needs, $needed"
    run="$run \"\$${pair#*:}\""
    has_line "$id" "$block" "          ${pair#*:}: \${{ needs.$needed.result }}"
    strict "$needed" "$(job "$needed")"
  done
  has_line "$id" "$block" "    name: $name"
  has_line "$id" "$block" "    needs: [$needs]"
  has_line "$id" "$block" "    if: \${{ always() && needs.changes.outputs.code != 'false' }}"
  has_line "$id" "$block" "$run"
}

# The parts run the test archive of their build job, so they never start without it.
archive_parts() { # archive_parts <parts id> <build id>
  local block
  block=$(job "$1")
  has_line "$1" "$block" "    needs: [changes, $2]"
  has_line "$1" "$block" "    if: \${{ !cancelled() && needs.changes.outputs.code != 'false' && needs.$2.result == 'success' }}"
}

final_job rust-ce-check "Rust Community Edition (--no-default-features)" \
  changes:CHANGES_RESULT rust-ce-build:BUILD_RESULT rust-ce-lint:LINT_RESULT rust-ce-part:PARTS_RESULT \
  talent-index-role:INDEX_ROLE_RESULT
final_job rust-ee-check "Rust Enterprise Edition (--all-features)" \
  changes:CHANGES_RESULT rust-ee-build:BUILD_RESULT rust-ee-lint:LINT_RESULT rust-ee-part:PARTS_RESULT
final_job frontend-e2e "Frontend Lint & E2E (Playwright)" frontend-e2e-part:PARTS_RESULT
archive_parts rust-ce-part rust-ce-build
archive_parts rust-ee-part rust-ee-build

[ "$failures" -eq 0 ] || exit 1
echo "require-parts tests passed"
