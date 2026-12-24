---
name: verify
description: "Veytor's mandatory verification gate. Run it on a committed feature branch before opening or updating a pull request, and finish it when CI is green. Runs the fast checks and the changed tests locally, takes the full Rust and Playwright suites (en-US and pt-BR, Light/Dark, .webm proof) from CI, and writes artifacts/verification/<change-id>/proof-manifest.json."
---

# /verify: Veytor verification gate

Usage: `/verify <change-id>`. The change ID is the issue number or the branch slug (for example `feat/candidate-table` -> `candidate-table`). Run it on the feature branch, on a committed HEAD.

A change is ready to merge **only** when every check below passes on the current `HEAD` and the proof manifest says so.

The gate has two parts, and both are mandatory:

- **Locally, before the pull request opens or gets a new commit:** formatting, clippy in both editions, the frontend checks, and the tests of what the change touches. Its mapped E2E scenarios run locally once, before the pull request opens; for a new commit on an open pull request, CI runs them.
- **In CI, on the pull request:** the full test suites of both editions and the full Playwright suite (`.github/workflows/ci.yml`). They do not have to run locally too. CI tests the head merged with `main`.

## 0. Preconditions

1. Run `git status`. Commit everything first: the proof must describe exactly `HEAD`. Any later commit invalidates the proof and needs a new `/verify` run.
2. Choose the ports and the test database for this run and export them as `API_PORT`, `WEB_PORT`, `PLAYWRIGHT_BASE_URL` and `DATABASE_URL`. Use a dedicated test database, never a development or production one. When several checkouts run in parallel, give each its own ports and database.

## 1. Backend checks (Rust): all must pass

Run from the workspace root. Zero warnings are allowed.

| Key in `checks` | Where | Command |
|---|---|---|
| `cargo_fmt` | Local | `cargo fmt --all -- --check` |
| `cargo_clippy_ce` | Local | `cargo clippy --workspace --exclude ats-ee --no-default-features --all-targets -- -D warnings` |
| `cargo_clippy` | Local | `cargo clippy --workspace --all-features --all-targets -- -D warnings` |
| `cargo_test_ce` | CI | `cargo nextest run --workspace --exclude ats-ee --no-default-features` and `cargo test --doc --workspace --exclude ats-ee --no-default-features` (Community Edition parity) |
| `cargo_test_ee` | CI | `cargo nextest run --workspace --all-features` and `cargo test --doc --workspace --all-features` (Enterprise Edition, `proptest` suites, `ats-diff-oracle`) |

Before opening the pull request, run the tests of what the change touches with a filter, for example `cargo nextest run -p ats-api -E 'test(name)'`. Each test key passes only when both of its commands pass in CI. `cargo nextest run` runs every test in its own process and does not run doctests, so `cargo test --doc` runs them with the same packages and features. `.config/nextest.toml` sets no retries and no filter. Install `cargo-nextest` 0.9.152 with `cargo install cargo-nextest --version 0.9.152 --locked` (CI pins the same version).

## 2. Frontend checks (TanStack + shadcn/ui): all must pass

| Key in `checks` | Command |
|---|---|
| `frontend_typecheck` | `pnpm --dir frontend typecheck` |
| `frontend_biome` | `npx @biomejs/biome check` |
| `frontend_build` | `pnpm --dir frontend build` |

While `frontend/package.json` does not exist yet, record these three keys as `"not_applicable"`. A change that touches anything under `frontend/` can never record them as `"not_applicable"`.

## 3. Headless browser E2E (Playwright/Chromium)

Required for every change that touches the UI, API behaviour visible in the UI, or i18n.

1. Find the change's scenarios in `FEATURE_MAP.md`. If the mapping is missing, adding the row and the spec is part of the change.
2. Start the API on `API_PORT` and the web app on `WEB_PORT`. Wait on readiness signals (health endpoint, `expect(...).toBeVisible()`, `waitForResponse`). Never sleep.
3. Before the pull request opens, run the mapped scenarios locally, headless, with video recording on (`use: { video: 'on' }`): `pnpm --dir frontend exec playwright test`.
4. Cover, for every mapped scenario:
   - **`en-US`** (default locale): all visible strings come from the English default keys.
   - **`pt-BR`** (through the locale switcher): translated text renders, and no raw i18n keys or English fallbacks leak where a translation exists.
   - **Light and Dark themes**: text and interactive elements pass contrast in both (REL-07).
5. The `e2e` key passes only when these scenarios passed locally before the pull request opened and the full suite, which includes them, passes in CI on `HEAD` (job `Frontend Lint & E2E (Playwright)`). A new commit on an open pull request does not need the local run again.
6. Copy the recorded `.webm` files of `HEAD` to `artifacts/verification/<change-id>/videos/`: from the local run when it ran on `HEAD`, otherwise from the `playwright-e2e-<shard>-<attempt>` artifacts of the green CI run on `HEAD` (`gh run download`). They must show the mapped scenarios in both locales and both themes.

Pure non-UI changes (backend or library work proven by `proptest` and unit tests) skip steps 1 to 4 and 6. CI still runs the full suite for them, and it must pass. A change that modifies a file under `frontend/` is never a pure non-UI change, unless every file it modifies there is one of these: the generated API types (`frontend/src/lib/api-types.gen.ts`), unit tests (`frontend/tests/`) or E2E support files (`frontend/e2e/support/`). Pages, components, translations, E2E specs and frontend dependencies always need steps 1 to 4 and 6.

## 4. Open the pull request

Push the feature branch and open a PR to `main` (`gh pr create --base main`). Never push to `main` directly. State the verified commit SHA in the PR description and attach the proof videos. CI then runs every check of this gate. When a job fails, reproduce the failing tests locally and fix the cause; a test that fails in CI is a failure even when it passes locally. Re-run a job only when the runner itself failed, never to get past a failing test.

## 5. Write the proof manifest

Write it only after every local check has passed on the current `HEAD` and every CI job of the PR is green on that same commit. Set `checks_passed` to `true` only when every key in `checks` is `"passed"` or a legitimate `"not_applicable"`. Never write a manifest for a failing run, and never edit one by hand to make it look green.

```bash
id=<change-id>; ci_run=<URL of the green CI run on HEAD>; dir=artifacts/verification/$id; mkdir -p "$dir/videos"
jq -n --arg id "$id" --arg sha "$(git rev-parse HEAD)" --arg ts "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --arg ci "$ci_run" \
  --argjson videos "$(find "$dir/videos" -name '*.webm' -size +0 | sort | jq -R . | jq -s .)" \
  '{ticket_id: $id, commit_sha: $sha, timestamp: $ts, checks_passed: true, ci_run: $ci,
    checks: {cargo_fmt: "passed", cargo_clippy_ce: "passed", cargo_clippy: "passed",
             cargo_test_ce: "passed", cargo_test_ee: "passed",
             frontend_typecheck: "passed", frontend_biome: "passed", frontend_build: "passed", e2e: "passed"},
    video_paths: $videos,
    locale_checks: {"en-US": true, "pt-BR": true},
    theme_checks: {light: true, dark: true}}' > "$dir/proof-manifest.json"
```

- `video_paths` are paths relative to the repo root. For a pure non-UI change use `[]` and omit the locale and theme checks.
- `artifacts/verification/` and `*.webm` are gitignored. Never commit them; attach the videos to the PR instead.

## 6. Hard rules (any violation = fail)

- **Zero-sleep:** no `sleep`, `waitForTimeout`, `thread::sleep`, `tokio::time::sleep` or fixed timers in tests. Use event-, condition- or response-based waits.
- **Zero-skip:** no `test.skip`, `test.only`, `test.fixme`, `describe.skip` or `#[ignore]`. Never "fix" a failing test by skipping, deleting or weakening it.
- **3-round repair limit:** a round is one failed `/verify` run followed by one repair attempt. After **3 consecutive failed rounds**, stop. Write down the failing check, the hypothesis and what was tried, and escalate to a human maintainer. Do **not** keep looping.
- **Tamper-proof governance:** never weaken, delete or bypass `REVIEW.md`, `FEATURE_MAP.md`, `RELIABILITY_CHECKLIST.yaml` (`REL-01` to `REL-09`), `.claude/settings.json` or this skill. Changes to them need a human-approved PR (see `.github/CODEOWNERS`).
