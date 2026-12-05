## Summary

<!-- Briefly describe what this pull request changes and why. -->

## Verification

Run `/verify` (`.claude/skills/verify/SKILL.md`) before opening or updating the pull request. All of these must pass with zero warnings:

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --exclude ats-ee --no-default-features --all-targets -- -D warnings`
- [ ] `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- [ ] Community Edition: `cargo nextest run --workspace --exclude ats-ee --no-default-features` and `cargo test --doc --workspace --exclude ats-ee --no-default-features`
- [ ] Enterprise Edition: `cargo nextest run --workspace --all-features` and `cargo test --doc --workspace --all-features`
- [ ] `cargo deny check licenses bans sources`
- [ ] Frontend: `pnpm --dir frontend typecheck`, `npx @biomejs/biome check`, and `pnpm --dir frontend build`
- [ ] Headless Playwright E2E (`pnpm --dir frontend exec playwright test`) for the scenarios mapped in `FEATURE_MAP.md`, in `en-US` and `pt-BR`, Light and Dark themes

## Checklist

- [ ] All code, comments, docs, commits, and default UI strings are in **English** (localized strings only under `frontend/src/locales/` and `crates/ats-core/src/country_packs/`)
- [ ] Community Edition crates (`ats-core`, `ats-api`, `ats-workers`) and `frontend/` do not import from `crates/ats-ee`
- [ ] No secrets, PII, or unapproved dependency licenses introduced
