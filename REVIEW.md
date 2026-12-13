# Veytor Code Review Rubric (Read from `origin/main`)

1. Start every review with the exact count of blocking `[Important]` findings.
2. Classify findings as `[Important]` (blocks merge), `[Nit]` (max 2, non-blocking), or `[Pre-existing]`.
3. Mandatory `[Important]` blockers:
   - Any non-English code, comment, commit message, or hardcoded UI string outside `locales/` or `country_packs/`.
   - Any cross-tenant query missing `organization_id` filtering.
   - Any import from `crates/ats-ee` inside Community Edition crates.
   - Any AI scoring path bypassing explicit candidate consent or audit logging.
   - Any test using `sleep`, `waitForTimeout`, `test.skip`, or `#[ignore]`.
   - Any leaked secret, PII in logs, or unapproved dependency license.
