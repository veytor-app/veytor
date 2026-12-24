# Veytor — Engineering Rules

## 1. Strict English-Only Policy
- 100% of code, identifiers, comments, commits, PRs, docs, ADRs, `GLOSSARY.md`, and default UI strings (`en-US`) MUST be in **English**.
- Non-English strings are allowed ONLY inside `frontend/src/locales/<locale>.json` and `crates/ats-core/src/country_packs/<iso>/`.

## 2. Open-Core Boundary
- `crates/ats-core`, `crates/ats-api`, `crates/ats-workers`, and `frontend/` are **AGPL-3.0** and MUST NEVER import from `crates/ats-ee`.
- `crates/ats-ee` is **Commercial Enterprise** (`--features enterprise`).
- Never add GPL/AGPL/SSPL/BSL dependencies; `cargo-deny` (`deny.toml`) enforces allowed permissive licenses.

## 3. Stack & Code Standards
- **Backend:** Rust (edition 2024, MSRV 1.89) with `Axum`, `SQLx`, and `Underway` on PostgreSQL 17 (`pgvector`). Code must be `cargo fmt` clean and pass `cargo clippy` with `-D warnings`.
- **Frontend:** React + TypeScript (`strict`) + TanStack (Router, Query, Table) + Tailwind CSS v4 + `shadcn/ui` primitives. Follow `docs/design/FRONTEND_GUIDELINES.md` and `.claude/skills/frontend-design/SKILL.md`.
- **Design:** every UI change MUST follow Veytor Option 2 (Nordic Precision) tokens (`frontend/src/styles/tokens.css`, `docs/design/BRAND_GUIDELINES.md`). Semantic tokens only; no hardcoded hex colors in components.
- **Reliability:** apply the rules in `RELIABILITY_CHECKLIST.yaml` (`REL-01` to `REL-09`) to every file they match. Reviews follow `REVIEW.md`.
- **Domain docs:** use the vocabulary in `GLOSSARY.md` and respect the decisions in `docs/adr/`. Specs live in `docs/specs/<feature-slug>.md`. These are created when first needed.

## 4. Verification Gate
- Never push directly to `main`. Work on an isolated feature branch and open a pull request.
- Every PR passes `/verify` (`.claude/skills/verify/SKILL.md`) before it merges. All of these must pass with zero warnings. The full test suites and the full Playwright suite run in CI on the PR; run everything else and the tests of what you changed locally before opening or updating it, and the mapped E2E scenarios locally before opening it (CI runs them for every later commit):
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --exclude ats-ee --no-default-features --all-targets -- -D warnings`
  - `cargo clippy --workspace --all-features --all-targets -- -D warnings`
  - `cargo nextest run --workspace --exclude ats-ee --no-default-features` and `cargo test --doc --workspace --exclude ats-ee --no-default-features` (Community Edition, in CI)
  - `cargo nextest run --workspace --all-features` and `cargo test --doc --workspace --all-features` (Enterprise Edition, in CI)
  - nextest runs one process per test and no doctests, hence the separate `cargo test --doc`. Install it pinned: `cargo install cargo-nextest --version 0.9.152 --locked`.
  - Frontend typecheck, lint, and build, plus headless Playwright E2E for the scenarios mapped in `FEATURE_MAP.md`, in `en-US` and `pt-BR`, Light and Dark themes.
- Zero `sleep` / `waitForTimeout` / `test.skip` / `#[ignore]` in tests. Max 3 repair rounds before escalating to human review.
- Never weaken `REVIEW.md`, `FEATURE_MAP.md`, `RELIABILITY_CHECKLIST.yaml`, `.claude/settings.json`, or `.claude/skills/verify/`.
