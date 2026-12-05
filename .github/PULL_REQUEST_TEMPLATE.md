## Summary

<!-- Briefly describe what this pull request changes and why. -->

## Verification

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy` and `cargo nextest` pass for both Community Edition and Enterprise Edition (or doc-only PR verified)
- [ ] `cargo deny check licenses bans sources` passes

## Checklist

- [ ] All code, comments, docs, commits, and default UI strings are in **English** (localized strings only under `frontend/src/locales/` and `crates/ats-core/src/country_packs/`)
- [ ] Community Edition crates (`ats-core`, `ats-api`, `ats-workers`) and `frontend/` do not import from `crates/ats-ee`
- [ ] No secrets, PII, or unapproved dependency licenses introduced
