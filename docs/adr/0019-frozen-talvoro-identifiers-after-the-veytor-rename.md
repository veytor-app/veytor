---
status: accepted
---

# Identifiers that keep the `talvoro` name after the rename to Veytor

On 2026-12-13 the project was renamed from Talvoro to Veytor. The GitHub organization moved from `talvoro` to `veytor-app`, and the repository from `talvoro/talvoro` to `veytor-app/veytor`. The rename PR changed two groups of names:

1. **Brand and prose.** This covers the product name, docs, UI copy, the OpenAPI title and descriptions, brand assets, links, issue templates, the `.test` and `.example` domains used in tests, the `veytor-ee` binary and the `@veytor/frontend` package. The privacy notices name the product, so each pack's `privacy` notice moved to version 2 (spec §6.2).
2. **Environment variables.** `TALVORO_*` variables became `VEYTOR_*`, with a transition alias. The code reads the `VEYTOR_*` name first. When it is unset or empty, the code falls back to the same variable under its `TALVORO_*` name, and errors always name the `VEYTOR_*` variable. The fallback lives in `ats_core::config::lookup_var`, `readVariable` in `frontend/e2e/support/target.ts`, and the two test knobs `VEYTOR_ISOLATION_SEED` and `VEYTOR_UPDATE_SNAPSHOTS`.

Everything else that carried the old name first stayed as it was. After 1.0.0 the names that a user, a candidate or an operator can see changed too, with the old ones still accepted. The rest is frozen.

## Decision

### Renamed, with the 1.0.0 name accepted until 2.0

Amended 2026-12-27 (Board): nothing a user, a candidate or an operator can see carries the old name, and the update to the new names signs nobody out and loses no setting. The first version of this ADR deferred these to a breaking-change window.

| Kind | New name | 1.0.0 name | How the old one is kept |
| --- | --- | --- | --- |
| Request header | `X-Veytor-Background` | `X-Talvoro-Background` | The server reads either. Sent with different values under both names, the request is `400 malformed-request`. |
| Request header | `Veytor-Portal-Session-Reference` | `Talvoro-Portal-Session-Reference` | As above. |
| Email header | `X-Veytor-Idempotency-Key` | `X-Talvoro-Idempotency-Key` | Every message carries both, with the same value. |
| Cookies | `__Host-veytor_session`, `__Host-veytor_portal`, `__Host-veytor_confirmation`, `__Host-veytor_sso` | the same with `talvoro` | The server sets the new name and reads it, else the old one. When both are present only the new one counts. Every answer that sets or clears the new name also clears the old one. |
| Browser cookie of the web app | `veytor_portal_org`, `__Host-veytor_portal_org` | the same with `talvoro` | As the cookies above. |
| Browser storage | `veytor.theme`, `veytor.locale`, `veytor.sidebar`, `veytor.organization`, `veytor.activeBusinessUnit.*` | the same with `talvoro` | The web app reads the new key, else moves the old value once. |

2.0 stops accepting, sending and clearing the old names.

The first version of this ADR also listed `X-Talvoro-Signature` and `X-Talvoro-Business-Unit`. Neither was ever part of the product: webhook deliveries were born with `X-Veytor-Signature` (ADR 0020), and a business-unit header was rejected (ADR 0003).

A frontend test (`frontend/tests/renamed-names.test.ts`) fails on any use of the old name in product code outside the names in this ADR.

### Frozen

These identifiers keep `talvoro`, also after 2.0. Renaming any of them would break a client or data that already exists, or would need a migration that buys nothing beyond the name.

- **Problem Details types** `urn:talvoro:problem:*`. Clients branch on them, and a type has no alias: an answer carries exactly one.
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
  - the `talvoro.fit-inputs.v1`, `talvoro.fit-criteria.v1`, `talvoro.rescore-evidence.v1`, `talvoro.offer-link.*`, `talvoro.screening-page.*`, `talvoro.mcp.*` and `talvoro.mcp-calls.v1` domains;
  - `talvoro:screening-key-check:v1`, `talvoro:screening-address:v1`, `talvoro:screening-message-id:v1` and `talvoro:messaging-webhook-secret:v1`;
  - `talvoro-secret:v1`, `talvoro-file-download-v1` and `talvoro/identity/v1`.

  A future version of one of these domains may use the new name, under a new version suffix, through the usual migration path.
- **Persisted content identifiers.** The assessment instrument id `talvoro-disc-v1` and the candidate export format id `talvoro.candidate-export`.
- **The API key prefix `tlv_`.** Keys that have already been issued carry it, and the server recognizes keys by it.
- **Environment fallbacks.** `TALVORO_*` variables, read when the `VEYTOR_*` one is unset (above). They go away as the Consequences say.
- **External names.** The `talvoro-bot` account.
- **History.** Accepted ADRs and `FEATURE_MAP.md` rows keep the names that were current when they were written.

## Consequences

- A search for `talvoro` in the repository still finds the identifiers listed above. That is expected. Any other hit is a leftover of the rename and should be fixed.
- New code uses `veytor` for new identifiers. That includes new headers, cookies, storage keys and database objects, and new versions of the frozen domains.
- Deployments should move their `TALVORO_*` variables to `VEYTOR_*`. The fallback is removed in a later change, once every setter has moved.
- Deployments that run the Enterprise binary must start `veytor-ee` instead of `talvoro-ee`.
