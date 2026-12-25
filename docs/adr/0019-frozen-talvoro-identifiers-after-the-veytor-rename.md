---
status: accepted
---

# Identifiers that keep the `talvoro` name after the rename to Veytor

On 2026-12-13 the project was renamed from Talvoro to Veytor. The GitHub organization moved from `talvoro` to `veytor-app`, and the repository from `talvoro/talvoro` to `veytor-app/veytor`. The rename PR changed two groups of names:

1. **Brand and prose.** This covers the product name, docs, UI copy, the OpenAPI title and descriptions, brand assets, links, issue templates, the `.test` and `.example` domains used in tests, the `veytor-ee` binary and the `@veytor/frontend` package. The privacy notices name the product, so each pack's `privacy` notice moved to version 2 (spec §6.2).
2. **Environment variables.** `TALVORO_*` variables became `VEYTOR_*`, with a transition alias. The code reads the `VEYTOR_*` name first. When it is unset or empty, the code falls back to the same variable under its `TALVORO_*` name, and errors always name the `VEYTOR_*` variable. The fallback lives in `ats_core::config::lookup_var`, `readVariable` in `frontend/e2e/support/target.ts`, and the two test knobs `VEYTOR_ISOLATION_SEED` and `VEYTOR_UPDATE_SNAPSHOTS`.

Everything else that carries the old name stays as it is, in two classes.

## Decision

### Deferred to an explicit breaking-change window

Each of these is a contract with a client or a browser. Renaming one changes the contract at once, and none of them can carry an alias the way an environment variable can. They change together in one announced window, decided separately:

- The headers `X-Talvoro-Background`, `X-Talvoro-Business-Unit`, `X-Talvoro-Idempotency-Key`, `X-Talvoro-Signature` (webhook receivers verify it), and `Talvoro-Portal-Session-Reference`.
- The cookies `__Host-talvoro_session`, `__Host-talvoro_portal` and `__Host-talvoro_sso`. Renaming them signs every user out.
- The Problem Details types `urn:talvoro:problem:*`. Clients branch on them.
- The browser storage keys `talvoro.theme`, `talvoro.locale`, `talvoro.sidebar`, `talvoro.organization` and `talvoro.activeBusinessUnit.*`. Renaming them resets every user's preferences.

### Frozen

These identifiers keep `talvoro` and are not renamed in the breaking-change window either. Renaming any of them would break data that already exists, or would need a migration that buys nothing beyond the name.

- **Database objects.** This covers:
  - roles: `talvoro_owner`, `talvoro_api`, `talvoro_app`, `talvoro_system_access`, and the `talvoro_assessment_*` and `talvoro_deletion_*` roles;
  - session settings: `talvoro.organization_id` and `talvoro.system_access`;
  - functions: `talvoro_current_organization`, `talvoro_append_only`, `talvoro_search_fold`, `talvoro_consent_active`, `talvoro_or_tsquery`, `talvoro_haversine_km`, `talvoro_no_truncate`, …;
  - indexes;
  - test databases: `talvoro_test` and `talvoro_t_*`.

  Row-level security policies and grants refer to these objects by name.
- **Applied migrations.** Files under `migrations/` are immutable once applied. SQLx checks their checksums.
- **Versioned hash, HMAC and key-derivation domains.** These strings are inputs to stored hashes, hash chains, signatures and derived keys. Changing one invalidates the AI audit chain, signed download links, derived secrets and stored digests. They are:
  - the AI audit domains `talvoro.ai-audit.v1`, `talvoro.ai-audit.v2`, `talvoro.ai-audit-verify.v1` and `talvoro.ai-inputs.v1`;
  - the digest domains `talvoro.criteria-digest.v2` and `talvoro.rediscovery-query.v1` (the embedding configuration digest is not in this list: no release stored a `talvoro.embedding-config.v2` digest, and its first stored version is `veytor.embedding-config.v3`, ADR 0012 section 2);
  - the `talvoro.login-throttle.*`, `talvoro.password-reset.*` and `talvoro.portal-link.*` domains;
  - `talvoro-secret:v1`, `talvoro-file-download-v1` and `talvoro/identity/v1`.

  A future version of one of these domains may use the new name, under a new version suffix, through the usual migration path.
- **Persisted content identifiers.** The assessment instrument id `talvoro-disc-v1` and the candidate export format id `talvoro.candidate-export`.
- **The API key prefix `tlv_`.** Keys that have already been issued carry it, and the server recognizes keys by it.
- **External names.** The `talvoro-bot` account.

## Consequences

- A search for `talvoro` in the repository still finds the identifiers listed above. That is expected. Any other hit is a leftover of the rename and should be fixed.
- New code uses `veytor` for new identifiers. That includes new headers, cookies, storage keys and database objects, and new versions of the frozen domains.
- Deployments should move their `TALVORO_*` variables to `VEYTOR_*`. The fallback is removed in a later change, once every setter has moved.
- Deployments that run the Enterprise binary must start `veytor-ee` instead of `talvoro-ee`.
