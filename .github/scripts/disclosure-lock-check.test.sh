#!/usr/bin/env bash
# Test for disclosure-lock-check.sh over a throwaway repository. Run: bash .github/scripts/disclosure-lock-check.test.sh
set -euo pipefail

check="$(cd "$(dirname "$0")" && pwd)/disclosure-lock-check.sh"
repo="$(mktemp -d)"
trap 'rm -rf "$repo"' EXIT
cd "$repo"

lock=packs/br/offers/esign_disclosure.lock
mkdir -p "$(dirname "$lock")"
printf '# comment\n1\ten-US\taaaa\n1\tpt-BR\tbbbb\n' >"$lock"
git init --quiet
git add .
git -c user.name=test -c user.email=test@example.com -c commit.gpgsign=false commit --quiet -m base
base="$(git rev-parse HEAD)"
failures=0

# expect <name> <pass|fail> <base>: runs the check on the working tree, then restores it.
expect() {
  local name="$1" expected="$2" from="$3" actual=pass
  bash "$check" "$from" >/dev/null 2>&1 || actual=fail
  if [ "$actual" = "$expected" ]; then
    echo "ok   - $name"
  else
    echo "FAIL - $name: expected $expected, got $actual"
    failures=$((failures + 1))
  fi
  git checkout --quiet -- .
  git clean --quiet -fd
}

expect "no change" pass "$base"
printf '2\ten-US\tcccc\n' >>"$lock"
expect "a new version" pass "$base"
sed -i 's/# comment/# reworded/' "$lock"
expect "a changed comment" pass "$base"
mkdir -p packs/eu/offers
printf '1\ten-US\tdddd\n' >packs/eu/offers/esign_disclosure.lock
expect "a new pack" pass "$base"
sed -i 's/aaaa/eeee/' "$lock"
expect "a changed line" fail "$base"
printf 'new wording\n' >packs/br/offers/esign_disclosure.1.en-US.txt
sed -i 's/aaaa/eeee/' "$lock"
expect "a text changed with its line" fail "$base"
sed -i '/pt-BR/d' "$lock"
expect "a removed line" fail "$base"
rm "$lock"
expect "a removed lock file" fail "$base"
printf '1\ten-US\teeee\n' >>"$lock"
expect "a second line for a published version" fail "$base"
expect "a base that is not there" fail 0000000000000000000000000000000000000000

if [ "$failures" -ne 0 ]; then
  echo "$failures case(s) failed"
  exit 1
fi
