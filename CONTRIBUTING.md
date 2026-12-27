# Contributing to Veytor

Thank you for your interest in **Veytor**!

## External Pull Requests Are Paused
External pull requests are paused for now, also after 1.0, so that contributors do not lose time on code that still changes. This file will say when they open.

### How You Can Contribute Right Now
- **Bug Reports:** Open a structured issue using our Bug Report form.
- **Country Compliance Pack Feedback:** Share regional hiring, privacy, or payroll compliance requirements (US, EU, Brazil, LatAm, etc.) in **GitHub Discussions**.
- **Architecture & Feature Ideas:** Join the conversation in **GitHub Discussions**.

## Running the Tests
The Rust test suites run with [`cargo-nextest`](https://nexte.st), one process per test. Install the pinned version that CI uses:

```bash
cargo install cargo-nextest --version 0.9.152 --locked
```

Each edition runs two commands; nextest does not run doctests, so `cargo test --doc` runs them:

```bash
# Community Edition
cargo nextest run --workspace --exclude ats-ee --no-default-features
cargo test --doc --workspace --exclude ats-ee --no-default-features

# Enterprise Edition
cargo nextest run --workspace --all-features
cargo test --doc --workspace --all-features
```

`.config/nextest.toml` sets no retries and runs every test even after a failure. The integration tests need PostgreSQL 17 with `pgvector` (`TEST_DATABASE_URL` or `DATABASE_URL`), Mailpit and a loopback S3 test server; `.github/workflows/ci.yml` shows how CI provides them.

## Language Policy (English-Only)
All code, comments, commit messages, pull requests, issues, documentation, and default UI strings (`en-US`) MUST be written in **English**. Localized translations live strictly under `frontend/src/locales/` and regional legal rules under `crates/ats-core/src/country_packs/`.

## Contributor License Agreement (CLA)
Once external pull requests open, all external contributors will be required to sign our Contributor License Agreement (CLA) before merge so Veytor can sustain both the AGPL-3.0 Community Edition and the commercial Enterprise Edition.
