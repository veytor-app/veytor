#!/usr/bin/env bash
# Fails when the locked dependency graph requires a newer Rust than the workspace declares.
#
# The workspace minimum is `rust-version` in the root Cargo.toml, inherited by every member. A
# dependency update changes Cargo.lock, and a locked package can raise the Rust floor above the
# declaration without anyone noticing (cargo only warns when the toolchain is older). This check
# turns that mismatch into a CI failure, so the declaration moves together with the lock.
set -euo pipefail

cd "$(dirname "$0")/../.."

metadata="$(cargo metadata --no-deps --format-version 1)"
declared="$(jq -r '.packages[] | select(.source == null) | .rust_version // "none"' <<< "$metadata" | sort -u)"
if [ "$(wc -l <<< "$declared")" -ne 1 ] || [ "$declared" = "none" ]; then
  echo "error: workspace members do not share one rust-version: $(tr '\n' ' ' <<< "$declared")" >&2
  exit 1
fi

# --locked: fail rather than resolve a graph other than the committed Cargo.lock.
# --all-features: the Enterprise build is the largest graph.
violations="$(
  cargo metadata --locked --all-features --format-version 1 \
    | jq -r --arg declared "$declared" '
        def version: split(".") | map(tonumber) | . + [0, 0] | .[0:3];
        ($declared | version) as $minimum
        | .packages[]
        | select(.rust_version != null)
        | select((.rust_version | version) > $minimum)
        | "\(.name) \(.version) requires Rust \(.rust_version)"
      '
)"

if [ -n "$violations" ]; then
  {
    echo "error: the workspace declares Rust $declared as its minimum, but the locked graph requires a newer Rust:"
    while IFS= read -r line; do printf '  %s\n' "$line"; done <<< "$violations"
    echo "Raise rust-version in Cargo.toml, with the spec's supported version, in the same change."
  } >&2
  exit 1
fi

echo "MSRV check passed: Rust $declared covers every package in the locked dependency graph."
