# Veytor

**Hire anywhere. Comply everywhere.**

Veytor is a **Global-First Open-Source AI-Native ATS** (*Service-as-a-Software*) built for transparent, consent-first hiring across global markets.

## Core Principles
- **Consent-First & Auditable AI:** Zero secret scraped dossiers. Candidates and recruiters get explainable match criteria with clickable evidence citations and immutable audit logs.
- **Global-First (`en-US`) + Modular Country Packs:** English default core with pluggable legal, privacy, currency, and channel packs (US/FCRA, EU/GDPR & AI Act, Brazil/LGPD, LatAm).
- **High-Performance Open-Core Stack:** Rust (`Axum` + `SQLx` + `Underway`), `PostgreSQL 17` (`pgvector`), and `React` + `TanStack` + `Tailwind CSS v4` + `shadcn/ui`.

## Licensing (Open Core)
- **Community Edition (`crates/ats-core`, `crates/ats-api`, `crates/ats-workers`, `frontend/`):** Licensed under **GNU AGPL-3.0** (`LICENSE`).
- **Enterprise Edition (`crates/ats-ee/`):** Licensed under the **Veytor Enterprise License** (`crates/ats-ee/LICENSE`), compiled conditionally via `--features enterprise`.
- **Brand & Trademarks:** Governed by `TRADEMARK.md`.

## Status
Veytor is in active pre-1.0 development. See `CONTRIBUTING.md` for how to participate via GitHub Discussions while external PRs are paused.

To install Veytor, follow [Install Veytor](docs/deployment/install.md). What v1 contains, what to do before an update, and its known limits are in the [v1 release notes](docs/releases/v1.md).
