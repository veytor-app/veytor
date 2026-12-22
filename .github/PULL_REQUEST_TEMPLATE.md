## Summary

<!-- Briefly describe what this pull request changes and why. -->

## Verification

Run `/verify <change-id>` (`.claude/skills/verify/SKILL.md`) on the committed `HEAD`. All of these must pass with zero warnings.

Locally, before opening or updating the pull request:

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --exclude ats-ee --no-default-features --all-targets -- -D warnings`
- [ ] `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- [ ] The Rust tests of what this change touches
- [ ] Dependency audit, as CI runs it: `cargo deny check licenses bans sources`
- [ ] Frontend: `pnpm --dir frontend typecheck`, `pnpm --dir frontend lint`, and `pnpm --dir frontend build`
- [ ] Headless Playwright E2E (`pnpm --dir frontend exec playwright test`) for the scenarios mapped in `FEATURE_MAP.md`, in `en-US` and `pt-BR`, Light and Dark themes. Required for every change that touches the UI, API behaviour visible in the UI, or i18n; a pure non-UI change runs none locally

In CI, on this pull request:

- [ ] Community Edition: `cargo nextest run --workspace --exclude ats-ee --no-default-features` and `cargo test --doc --workspace --exclude ats-ee --no-default-features`
- [ ] Enterprise Edition: `cargo nextest run --workspace --all-features` and `cargo test --doc --workspace --all-features`
- [ ] The full Playwright suite (job `Frontend Lint & E2E (Playwright)`)
- [ ] `artifacts/verification/<change-id>/proof-manifest.json` was written for this `HEAD` after CI was green, with every check passed

Verified commit SHA: <!-- the full SHA that `/verify` ran on; a later commit needs a new run -->

Proof videos: <!-- attach the recorded `.webm` files when E2E applies; never commit them -->

## Checklist

- [ ] All code, comments, docs, commits, and default UI strings are in **English** (localized strings only under `frontend/src/locales/` and `crates/ats-core/src/country_packs/`)
- [ ] Community Edition crates (`ats-core`, `ats-api`, `ats-workers`) and `frontend/` do not import from `crates/ats-ee`
- [ ] No secrets, PII, or unapproved dependency licenses introduced
