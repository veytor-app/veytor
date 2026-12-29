# Veytor

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/veytor-wordmark-light.svg">
  <img src="assets/brand/veytor-wordmark-dark.svg" alt="Veytor" height="48">
</picture>

**Find the right people. Know why.**

Veytor is the **open-source hiring platform that shows its reasoning and respects consent**: a global-first, AI-native applicant tracking system.

## Core Principles
- **Consent-First & Auditable AI:** Zero secret scraped dossiers. Candidates and recruiters get explainable match criteria with clickable evidence citations and immutable audit logs.
- **Global-First (`en-US`) + Modular Country Packs:** English default core with pluggable legal, privacy, currency, and channel packs (US/FCRA, EU/GDPR & AI Act, Brazil/LGPD, LatAm).
- **High-Performance Open-Core Stack:** Rust (`Axum` + `SQLx` + `Underway`), `PostgreSQL 17` (`pgvector`), and `React` + `TanStack` + `Tailwind CSS v4` + `shadcn/ui`.

## Licensing (Open Core)
- **Community Edition (`crates/ats-core`, `crates/ats-api`, `crates/ats-workers`, `frontend/`):** Licensed under **GNU AGPL-3.0** (`LICENSE`).
- **Enterprise Edition (`crates/ats-ee/`):** Licensed under the **Veytor Enterprise License** (`crates/ats-ee/LICENSE`), compiled conditionally via `--features enterprise`.
- **Brand & Trademarks:** Governed by `TRADEMARK.md`.

## Status
The current version is the [latest release on GitHub](https://github.com/veytor-app/veytor/releases/latest). External pull requests are paused; `CONTRIBUTING.md` says how to take part through GitHub Discussions.

To install Veytor, follow [Install Veytor](docs/deployment/install.md). What v1 contains, what to do before an update, and its known limits are in the [v1 release notes](docs/releases/v1.md). The [1.1.0 release notes](docs/releases/v1.1.md) build on them: what is new, how to update from 1.0.0, and the new limits.
