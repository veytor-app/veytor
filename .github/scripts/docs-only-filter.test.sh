#!/usr/bin/env bash
# Unit test for docs-only-filter.sh over file-list fixtures. Run: bash .github/scripts/docs-only-filter.test.sh
set -euo pipefail

filter="$(dirname "$0")/docs-only-filter.sh"
failures=0

# expect <name> <expected output> <file list>
expect() {
  local name="$1" expected="$2" files="$3" actual
  actual="$(printf '%s' "$files" | bash "$filter")"
  if [ "$actual" = "$expected" ]; then
    echo "ok   - $name"
  else
    echo "FAIL - $name: expected code=$expected, got code=$actual"
    failures=$((failures + 1))
  fi
}

expect "docs only" false $'docs/specs/ats-001.md\ndocs/adr/0003-tenancy.md\n'
expect "docs, non-Markdown file" false $'docs/design/logo.svg\n'
expect "root Markdown only" false $'README.md\nGLOSSARY.md\nFEATURE_MAP.md\n'
expect "docs and root Markdown" false $'docs/specs/ats-002.md\nCLAUDE.md\n'
expect "compiled notice Markdown under crates/" true $'crates/ats-core/src/country_packs/br/notices/privacy.md\n'
expect "nested Markdown outside docs/" true $'frontend/README.md\n'
expect "workflow change" true $'.github/workflows/ci.yml\n'
expect "CODEOWNERS change" true $'.github/CODEOWNERS\n'
expect "filter script change" true $'.github/scripts/docs-only-filter.sh\n'
expect "mixed docs and code" true $'docs/specs/ats-001.md\ncrates/ats-api/src/main.rs\n'
expect "mixed root Markdown and lockfile" true $'README.md\nCargo.lock\n'
expect "root non-Markdown file" true $'deny.toml\n'
expect "upper-case extension" true $'README.MD\n'
expect "directory named like docs" true $'docsite/index.md\n'
expect "quoted unusual path" true $'"docs/caf\\303\\251.md"\n'
expect "empty list fails closed" true ''
expect "blank lines only fail closed" true $'\n\n'
expect "database guide, read by tests" true $'docs/deployment/database.md\n'
expect "messaging guide, read by tests" true $'docs/deployment/messaging.md\n'
expect "database guide among other docs" true $'README.md\ndocs/deployment/database.md\ndocs/adr/0003-tenancy.md\n'
expect "messaging guide among other docs" true $'docs/adr/0003-tenancy.md\ndocs/deployment/messaging.md\nREADME.md\n'
expect "other deployment docs" false $'docs/deployment/storage.md\ndocs/deployment/database.md.bak\n'

# Every file under docs/ that code under crates/ or .github/scripts/ reads must count as code.
# In crates/, a read is a string literal that is a path into docs/ (`include_str!` and the like);
# in .github/scripts/, any path under docs/ outside a comment. This filter and its test name docs
# files without reading them.
root="$(cd "$(dirname "$0")/../.." && pwd)"
crate_reads="$(grep -rhoIE '"/?(\.\./)*docs/[^" ]+"' "$root/crates" | tr -d '"' | sed -E 's#^/?(\.\./)*##' || true)"
script_reads="$(grep -rhvE --exclude='docs-only-filter*' '^[[:space:]]*(#|//)' "$root/.github/scripts" \
  | grep -oE '\bdocs/[A-Za-z0-9_./-]*[A-Za-z0-9_-]' || true)"
# A scan that finds nothing is broken, not clean: both places read docs/ today.
for scan in crate_reads script_reads; do
  [ -n "${!scan}" ] || { echo "FAIL - $scan: the scan found no read of docs/"; failures=$((failures + 1)); }
done
while IFS= read -r path; do
  [ -n "$path" ] || continue
  expect "read by a test or script: $path" true "$path"
done <<< "$(printf '%s\n%s\n' "$crate_reads" "$script_reads" | sort -u)"

if [ "$failures" -ne 0 ]; then
  echo "$failures fixture(s) failed"
  exit 1
fi
echo "all fixtures passed"
