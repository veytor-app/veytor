# Offline Enterprise License Validation

- **Status:** Draft (revision 1). Slices S1 to S3 are ready to file once this spec is merged. Every dependency of this epic is on `main` (ATS-001 S1, S4, S6, S10: the `veytor-ee` binary, `Extensions`, the role matrix, `client_reviewer`, the edition parity transcript). The Enterprise features of other epics still in flight (OIDC Single Sign-On, ATS-001 S11a; the Outcome Ledger and the white-label Shortlist Room, ATS-013 S5; digital onboarding, ATS-015; the AI interview room, ATS-010) adopt the gate through the coverage rule of §6.5, whichever of the two lands second (§11.4). The slices build on the architecture decisions A1 to A5 (§11.2), which the CTO answers in an ADR (an amendment of ADR 0003 §5) before S1's own code starts.
- **Edition:** the license verifier, the trusted keys, and the issuing tool are Enterprise (`crates/ats-ee`, commercial). The gate seam, the effective edition, the status route, and the settings page are Community Edition (`AGPL-3.0-only`: `ats-core`, `ats-api`, `frontend/`), so both builds serve one OpenAPI contract and the Community build answers every route (§8). No Community crate names `ats_ee` (ADR 0003 §5).
- **Epic:** ATS-022. Depends on ATS-001 (`docs/specs/multi-tenant-workspaces.md`, ADR 0003: the edition split, `Extensions`, `client_reviewer`, the edition parity transcript, `bootstrap`).

## 1. Why

Veytor is open core. A company that self-hosts the Enterprise build pays for it, and many of them run in networks that forbid outbound calls, or simply refuse a product that reports home. So the license must be checkable **offline**: a signed key that the server verifies with a public key it already carries, with no network call, no telemetry, and no activation server.

The license must also fail gracefully. A missing, tampered, malformed, or expired key never stops the server and never locks anyone out: the organization keeps every Community Edition feature, its data stays where it is, and the Enterprise features come back as soon as a valid key is configured. A license is a commercial switch, never a hostage.

## 2. Scope

The epic's acceptance criteria (the epics pack) and nothing more. Anything beyond them is in §12, Phase 2.

1. **Offline Ed25519 verification** of the `VEYTOR_LICENSE_KEY` payload: `org_id`, `tier`, `max_seats`, `enabled_modules`, `expires_at` (§5, §6.1, §6.2).
2. **A runtime feature gate** that unlocks the Enterprise modules `sso_saml`, `white_label_rpo`, `outcome_ledger`, `enterprise_country_packs`, and `advanced_compliance_exports`, with a graceful fallback to the Community Edition when the key is absent, invalid, or expired (§6.3 to §6.6).
3. **An admin License Status page** at `/settings/license`, showing the active tier, the expiration, and the enabled modules (§9 S3).
4. **Verification:** `proptest` proving that tampered, malformed, or expired keys always fall back cleanly to the Community Edition; a differential test confirming that the Community binary (`--no-default-features`) builds and passes every core test with zero `ats-ee` dependency (§10).

## 3. Out of scope

- **Any network call for licensing:** activation, revocation lists, usage reports, or telemetry. The verifier is a pure function (§6.2).
- **Seat enforcement.** `max_seats` is shown, and the page warns when active users exceed it; nothing is refused (P3, §12).
- **Entering the key in the UI.** The operator sets `VEYTOR_LICENSE_KEY` and restarts the server; the page says how (P4, §12).
- **SAML.** The module keeps the name `sso_saml` from the epic and gates the Enterprise Single Sign-On that exists (OIDC, ATS-001 S11a). SAML itself stays deferred, as ADR 0003 §5 decides.
- **Protection against a modified binary.** `crates/ats-ee` is source-available; anyone can rebuild it with another key. The license is a commercial and integrity control against forged and altered keys, not copy protection (§6.7).
- Everything listed in §12 (Phase 2).

## 4. Conventions for every slice

Everything in §4 of the shared core spec and of the multi-tenant spec applies: typed configuration, no PII and no secrets in logs, the injectable clock (never the system clock directly), no `sleep`, `404` for another organization's IDs and `403` inside the caller's organization, the cross-tenant proptest extended when an operation is added, and the edition parity transcript extended when a request is added. In addition:

- **No new crate.** Ed25519 uses `ring::signature` and the encodings use `base64`, both already in the dependency tree and on the `deny.toml` allow list (A1). `crates/ats-ee/Cargo.toml` gains them as direct dependencies at the workspace's versions.
- **No migration and no new table.** The license lives in configuration; the seat count reads `users` (§6.4).
- **The key is configuration, not a secret, but logs and API responses never contain it.** Logs name a key by its `license_id` once it is verified, and an unverified key only by its position in the list and a reason code (§6.6).

## 5. The license key

### 5.1 Format

```
vtylic1.<payload>.<signature>
```

- `vtylic1` is the format and version prefix.
- `<payload>` is the license payload (§5.2), serialized as UTF-8 JSON and encoded as base64url without padding (RFC 4648 §5).
- `<signature>` is the 64-byte Ed25519 signature (RFC 8032) over the ASCII bytes of `vtylic1.<payload>` (the prefix, the dot, and the encoded payload, exactly as they appear in the key), encoded as base64url without padding.
- A key is at most 8 KiB. Leading and trailing whitespace is trimmed before verification, so the **canonical key text** is the trimmed text; any other whitespace makes the key malformed.

`VEYTOR_LICENSE_KEY` holds one key, or several separated by commas, for an install that hosts several licensed organizations (P2), at most 64 (entries beyond the 64th are logged and ignored). It may be unset or empty.

### 5.2 Payload

| Member | Type | Rule |
| :--- | :--- | :--- |
| `license_id` | string | A UUID; names the license in logs, support, and on the page. |
| `licensee` | string | 1 to 200 characters; the customer's legal name, shown on the page. |
| `org_id` | string | A UUID; the organization the license is for (§6.3). |
| `tier` | string | `^[a-z][a-z0-9_]{0,31}$`, for example `enterprise`; shown on the page, never used to gate (modules gate). |
| `max_seats` | integer | 1 to 1,000,000. |
| `enabled_modules` | array of strings | 0 to 32 entries, each `^[a-z][a-z0-9_]{0,63}$`, no duplicates. Known names are the modules of §6.5; an unknown name is kept as an unsupported module (P5). |
| `issued_at` | string | RFC 3339 with an offset. |
| `expires_at` | string | RFC 3339 with an offset, later than `issued_at`. |

Unknown members are ignored, so a later issuer can add members within `vtylic1` without breaking older servers. Every listed member is required.

### 5.3 Issuing tool (EE)

A binary target `veytor-license` of `crates/ats-ee` (`required-features = ["enterprise"]`, A2), for the vendor and for tests:

- `veytor-license keygen --out <dir>` writes a new Ed25519 key pair: the private key as PKCS#8 (file mode `0600`) and the public key as base64url.
- `veytor-license issue --private-key <file> --payload <file.json>` validates the payload against §5.2 and prints the key.
- `veytor-license inspect` reads a key from standard input and prints its payload, and whether a key trusted by this build signed it (`trusted`, `test`, or `untrusted`), and never prints the private key.

The vendor's production private key never enters the repository, CI, or any server (§11.1, Board item).

## 6. Rules

### 6.1 Trusted keys (EE)

- `crates/ats-ee` holds the **production public keys** as constants: a list, so a new signing key can be added before the old one is retired. A key signed by any other key is invalid.
- The **test key pair** is committed under `crates/ats-ee/tests/fixtures/` and labelled as a test key in its file name and header comment. The shipped binary `veytor-ee` never trusts it: a unit test asserts that the production list excludes the test public key, and an S1 test runs the real `veytor-ee` binary target (not `veytor-ee-test`) with a test-signed fixture key in `VEYTOR_LICENSE_KEY` and asserts that the key is rejected (`bad_signature` in `rejected_keys` of `GET /v1/license`, state `absent`). So an entry point wired to the test key fails a test, not only a constant.
- A second binary target, `veytor-ee-test`, is identical to `veytor-ee` except that it trusts only the test public key. It exists for the parity and integration tests and is never shipped (the E2E server is the example `phone_ee`, which trusts the same key only); the release build is `cargo build -p ats-ee --features enterprise --bin veytor-ee` (A2). Its licenses report `test_license: true` (§7.2), and it logs a warning at startup that it is not for production.
- No configuration, environment variable, or file changes the trusted keys at run time. A runtime switch would let any self-hosting operator sign their own license.

### 6.2 Verification (EE)

`verify(key: &str, trusted: &[PublicKey]) -> Result<License, LicenseError>` is a pure function: no I/O, no clock, no network, no global state. A source test proves the license module names no network, file, or clock API. It checks, in this order, and stops at the first failure:

1. Size and shape: at most 8 KiB, exactly three dot-separated segments, the prefix exactly `vtylic1` → otherwise `malformed`. Steps 1 and 2 check syntax and encoding only: step 2 decodes both segments, and neither step ever parses the payload JSON.
2. Canonical base64url without padding in both segments (a padded, non-canonical, or non-alphabet encoding fails), and a signature of exactly 64 bytes → otherwise `malformed`.
3. The Ed25519 signature over `vtylic1.<payload>` verifies under one of the trusted keys (`ring`'s verification, which rejects non-canonical signatures) → otherwise `bad_signature`. The payload JSON is parsed only after this step.
4. The payload parses as JSON and meets every rule of §5.2 → otherwise `invalid_payload`. A payload that is correctly signed by a trusted key but breaks a §5.2 rule is therefore `invalid_payload`, never a license.

`LicenseError` carries only the reason code. Expiry is not checked here: an expired license is still a verified license (§6.3).

### 6.3 From keys to an organization's license (EE)

At startup `veytor-ee` reads `VEYTOR_LICENSE_KEY`, splits it at commas, trims each entry, skips empty entries, and verifies each one.

- A key that fails verification is **rejected**: it is logged (§6.6), counted in `rejected_keys` (§7.2), and has no other effect. A rejected key never changes any organization's license.
- A verified license applies to **its `org_id` only**. Other organizations of the same install run as the Community Edition (P2).
- When several verified licenses name one organization, the one with the latest `expires_at` applies (on a tie, the latest `issued_at`, then the greatest `license_id`), so a renewal can be added before the old key is removed. There is no not-before check: a renewal issued ahead of its term applies at once, by design (`issued_at` is informational and only orders ties).
- The keys are read once, at startup. A changed key takes effect after a restart (P4).

For an organization and the current time from the injectable clock, the gate answers a **license state**:

| State | When |
| :--- | :--- |
| `community_build` | The server is the Community binary `ats-api`. It never reads `VEYTOR_LICENSE_KEY`; when the variable is set it logs once that license keys apply to the Enterprise build only. |
| `absent` | The Enterprise build, and no verified license names the organization. |
| `valid` | The applying license has `now < expires_at`. |
| `expired` | The applying license has `now >= expires_at`. |

The state is computed for every request from the clock, so a license expires at `expires_at` while the server runs, with no restart and no job (§6.4).

### 6.4 Effective edition and graceful fallback (CE seam, EE gate)

- The **effective edition** of an organization is `enterprise` when its state is `valid`, and `community` otherwise. `Me.edition` reports it (amending ADR 0003 §5, which reported the build; A3).
- An organization in the `community` effective edition behaves exactly as it would on the Community binary for every request made by a user who is not a `client_reviewer`: the edition parity transcripts of S2 prove it byte for byte (§10).
- `GET /v1/edition` (public, before sign-in; ATS-001 S11a) reports `enterprise` when the build is Enterprise and at least one verified license is `valid`, and `community` otherwise. It names no organization and no license. A sign-in page of an organization without a license may then offer an entry that answers as for an organization without configuration (§6.5).
- **Fallback never deletes or hides data.** Enterprise configuration (for example an SSO configuration) and Enterprise records (for example `client_reviewer` memberships) are kept. Their features work again as soon as a valid license applies.
- **Fallback never weakens privacy.** The Enterprise `PiiMasker` stays composed in `veytor-ee` whatever the license state; a `client_reviewer` is masked when the module is on and has no access when it is off (§6.5). Neither build ever shows a `client_reviewer` an unmasked value.
- **Fallback never ends a session and never blocks sign-in.** Password sign-in, password reset, and invitations work in every state.
- **Seats.** `seats_used` is the number of the organization's users whose status is `active`; API keys are not seats. When `seats_used > max_seats`, the status reports `over_seat_limit: true` and the page warns. Nothing is refused (P3).
- **Expiring soon.** A `valid` license whose `expires_at` is within 30 days of now reports `expires_soon: true`, and the page warns.

### 6.5 Enterprise modules and the coverage rule

The gate answers `allows(organization, module, now)`: true only when the organization's state is `valid` and the module is in its license's `enabled_modules`. Every Enterprise feature belongs to exactly one module of this list, or to the **base**, which needs only a `valid` license:

| Module | Enterprise features it unlocks (on `main` or specced) |
| :--- | :--- |
| `sso_saml` | Enterprise Single Sign-On: the OIDC configuration routes and sign-in of ATS-001 S11a; SAML when it lands (Phase 2). |
| `white_label_rpo` | External-client units: the `client_reviewer` role and its masked access (ATS-001 S10), the white-label Shortlist Room of an external client (ATS-013 S5). |
| `outcome_ledger` | The Outcome Ledger, its sweep, and its routes (ATS-013 S5). |
| `enterprise_country_packs` | Country Pack features of the Enterprise build: the digital onboarding checklists of ATS-015. |
| `advanced_compliance_exports` | Compliance exports of the Enterprise build. None is specced yet; the module is reserved so a later epic needs no amendment here. |
| base | Enterprise features of the Enterprise build that no module names, for example the AI interview room of ATS-010. |

When a feature's module is not allowed for the caller's organization:

- **Routes.** Every Enterprise operation carries `x-enterprise-module: <module or base>` in the OpenAPI document and answers `403 enterprise-feature` after authentication and the `Origin` check, whatever the caller's permissions, as the Community build does (ADR 0003 §5 and the multi-tenant spec §9.2.1). The one exception is a public route that must not reveal an organization's license, such as `POST /v1/auth/sso/start`: it answers as it does for an organization without an enabled configuration (`400 sso-not-available`, one body). The public SSO callback takes its organization from the saved flow (multi-tenant spec §9.2.1) and asks the gate for that organization **before it contacts the provider or issues a session**; when `sso_saml` is not allowed (for example after `expires_at`, with the flow started while the license was valid), it fails with the same generic response as an expired or reconfigured flow, with no provider exchange and no session.
- **`client_reviewer`** (`white_label_rpo`). Granting it (invitation, membership change, acceptance) answers `403 enterprise-feature`. `PUT /v1/users/{id}/memberships` sends the whole set, so it refuses only a **new** grant: a (business unit, `client_reviewer`) pair the user does not already hold, compared with the stored rows inside the write transaction. A stored pair sent again unchanged is accepted and stays inert; removing it, or changing it to another role, is always allowed; changing another role to `client_reviewer`, or adding one on another unit, is refused and writes nothing. An existing `client_reviewer` membership is **inert**: `AuthContext` does not load it, so its holder has no role and no access in that unit (`404` for the unit's resources, as for a unit they do not belong to), and sees nothing unmasked. **"No memberships" is not "all memberships inert".** On `main`, a `member` with an empty membership map gets the organization permissions of the `member` row (`users.read`, `roles.read`), which a `client_reviewer` row does not grant. A user whose memberships are all inert therefore holds **no organization permission beyond what a `client_reviewer` holds** (none that reads the staff directory or the roles), in both builds: the permission load records that memberships existed and were dropped, and does not fall back to the `member` row. This holds in both builds, so a database moved from `veytor-ee` to `ats-api` never shows a `client_reviewer` an unmasked value. The Team page still lists the membership, marked inactive (§9 S3).
- **Extensions and jobs.** An Enterprise implementation in `Extensions` (for example the `OutcomeLedger`) asks the gate before it acts and does the Community implementation's thing when its module is not allowed (for the ledger: records nothing). A scheduled Enterprise job skips organizations whose module is not allowed.

**Coverage test.** The inventory is derived independently of what the Enterprise code declares. One test (a) diffs the `veytor-ee` OpenAPI document against `ats-api`'s: every operation present only in `veytor-ee`, or whose Community answer to the scenario's normal request is `403 enterprise-feature` (the invitation and membership routes answer it only for a `client_reviewer` request, so they do not count), must carry `x-enterprise-module`, and the reverse (an annotated operation that is neither) fails; (b) for every annotated operation, calls it on `veytor-ee-test` as an owner of an organization whose license lacks that module (and, for base, of an organization without a license) and asserts `403 enterprise-feature` or the documented exception; and (c) checks one **registry** that lists every Enterprise `Extensions` implementation and every Enterprise job composed by `veytor-ee`, against the actual composition (an implementation or job composed and not listed fails), where each entry has a module-off integration test that shows the Community behavior. An Enterprise feature that lands later adds its extension and passes this test in its own slice (§11.4).

### 6.6 Logging and startup

- At startup `veytor-ee` logs one event per configured key: `license.loaded` with `license_id`, `org_id`, `tier`, `expires_at`, and the modules; or `license.rejected` with the key's position in the list and the reason code (`malformed`, `bad_signature`, `invalid_payload`). Never the key, a segment of it, or the payload of a rejected key.
- It logs `license.expired` with `license_id` and `org_id` once per process, at the first request that finds a license expired.
- The server always starts, whatever the keys. A rejected key is a warning, not an error.

### 6.7 Threat model (what the gate does and does not stop)

| Threat | Answer |
| :--- | :--- |
| A forged key (any signer but the vendor) | `bad_signature`; no change (§6.2). |
| A real key with an edited payload (another `org_id`, more modules, a later `expires_at`) | The signature covers the encoded payload, so `bad_signature`. |
| A valid key copied to another organization | It applies only to its `org_id` (§6.3). |
| A valid key copied to another install | **Not stopped.** The binding is the `org_id`, and `bootstrap --org-id` (§7.5) lets any install create an organization with that ID, so a copied key works on any install that does. The license term and the contract are the control. A license key is not a secret, but logs and API responses never contain it (§6.6). |
| An operator setting the clock back | Not stopped; offline verification has no trusted time. Logged expiry events and the license term are the commercial control. |
| A rebuilt binary with another trusted key | Not stopped; `crates/ats-ee` is source-available. Its license forbids it. |
| Resource exhaustion through the variable | The 8 KiB limit per key and at most 64 keys; the server logs and ignores entries beyond 64. |

## 7. Contracts

### 7.1 Permissions (amends the multi-tenant spec §6.2)

| Permission | Scope | Granted to |
| :--- | :--- | :--- |
| `license.read` | org | owner, admin, and organization-wide `admin` API keys |

The role matrix snapshot and `GET /v1/roles` change accordingly, in both builds.

### 7.2 `GET /v1/license` (both builds, S1)

| Route | Permission | Response | Errors |
| :--- | :--- | :--- | :--- |
| `GET /v1/license` | `license.read` | `200 LicenseStatus` | `401 unauthenticated`, `403 forbidden` |

```
LicenseStatus = {
  build: "community" | "enterprise",
  edition: "community" | "enterprise",        // effective edition of the caller's organization (§6.4)
  state: "community_build" | "absent" | "valid" | "expired",
  license: null | {                            // null for community_build and absent
    license_id, licensee, tier, max_seats,
    issued_at, expires_at,
    enabled_modules: EnterpriseModule[],       // known modules of the license, in the order of §6.5
    unsupported_modules: string[],             // unknown names, sorted
    expires_soon: boolean,
    test_license: boolean
  },
  active_modules: EnterpriseModule[],          // the modules allowed now; [] unless state is valid
  seats_used: integer,
  over_seat_limit: boolean,                    // false when license is null
  rejected_keys: [{ position: integer, reason: "malformed" | "bad_signature" | "invalid_payload" }]
}
EnterpriseModule = "sso_saml" | "white_label_rpo" | "outcome_ledger" | "enterprise_country_packs" | "advanced_compliance_exports"
```

- The Community build answers `build: "community"`, `edition: "community"`, `state: "community_build"`, `license: null`, `active_modules: []`, `rejected_keys: []`, and the real `seats_used`.
- `rejected_keys` is install-wide (a rejected key names no organization, §6.3) and reveals only positions and reason codes.
- The response is never cached (`Cache-Control: no-store`).

### 7.3 `Me` (both builds)

- `Me.edition` is the effective edition (§6.4; S2 switches it from the build's edition).
- `Me.enterprise_modules: EnterpriseModule[]` is new (S1): the organization's `active_modules`, `[]` in the Community build. The frontend shows an Enterprise feature only when its module is in this list, and base features only when `Me.edition` is `enterprise`.

### 7.4 Configuration

| Variable | Build | Meaning |
| :--- | :--- | :--- |
| `VEYTOR_LICENSE_KEY` | Enterprise | One or more keys, comma-separated (§5.1). Unset or empty: every organization is `absent`. |

### 7.5 `bootstrap --org-id` (both builds, S1)

`bootstrap` gains an optional `--org-id <uuid>` that creates the first organization with that ID, so an operator can bootstrap the organization a license was issued for, and the E2E setup can bootstrap the organizations its fixture licenses name. With `--if-absent`, an existing organization with the same slug and ID succeeds; the same slug with another ID fails as today's `SlugTaken`.

## 8. Edition split

| Part | Edition |
| :--- | :--- |
| The `LicenseGate` seam in `Extensions`, the license state and effective edition types, `EnterpriseModule`, `license.read`, `GET /v1/license`, `Me.enterprise_modules`, the inert `client_reviewer` rule, the `x-enterprise-module` extension and the coverage test's harness, `bootstrap --org-id`, the settings page | CE (`ats-core`, `ats-api`, `frontend/`). The Community `LicenseGate` answers `community_build` and allows nothing. |
| The key format, the verifier, the trusted keys, the key reading at startup, the Enterprise `LicenseGate`, `veytor-license`, `veytor-ee-test`, the coverage test's run | EE (`crates/ats-ee`) |

No Community crate names `ats_ee` (ADR 0003 §5); the existing boundary test keeps proving it.

## 9. Slices

Three slices: the epic is one capability with a small surface, no table, and no migration. S1 delivers the API contract, so S3 starts as soon as S1 merges, in parallel with S2. S1 and S2 change authorization (a new permission; inert `client_reviewer` memberships) and cryptography, so they stay at the smaller end.

**Files and tables shared with epics in flight** (no slice adds a table):

| Slice | Shared files |
| :--- | :--- |
| S1 | `Extensions` (`crates/ats-core/src/extensions.rs`; ATS-010 S3, ATS-013 S5, ATS-015, ATS-021 S4 add extensions), `crates/ats-ee/src/lib.rs` and `crates/ats-ee/Cargo.toml` (ATS-010, ATS-013 S5, ATS-015), the role matrix and its snapshot (`crates/ats-core/src/auth/permissions.rs`; most epics add permissions), `Me` (`crates/ats-api/src/routes/auth.rs`), `crates/ats-api/src/cli.rs` (`bootstrap`), configuration, `openapi/openapi.json`, the generated types, the E2E servers and organizations (`frontend/playwright.config.ts`, `frontend/e2e/support/global-setup.ts`, `accounts.ts`, `editions.ts`). |
| S2 | `AuthContext` membership loading (`crates/ats-core/src/auth/`), `BusinessUnitRole::grantable_in` and the team routes' edition checks (`crates/ats-api/src/routes/users.rs`, `invitations.rs`), the edition parity runner and transcripts (`crates/ats-diff-oracle`, `crates/ats-ee/tests/edition_parity.rs`; ATS-013, ATS-014, ATS-021 extend the scenario), the OpenAPI annotations of Enterprise operations (ATS-001 S11a, ATS-010 S3, ATS-013 S5, ATS-015 add them), `docs/deployment/`. |
| S3 | The settings sub-navigation and router (`frontend/src/routes/_app/settings/`; ATS-005, ATS-014 S5, ATS-001 S11b add pages), the team invite and access components (`frontend/src/components/team/`), the roles page (`frontend/src/components/roles/`), the locale bundles `frontend/src/locales/en-US.json` and `pt-BR.json`, `frontend/e2e/`. |

### S1. License keys, the verifier, the gate seam, and the status API contract (backend; full gate)

1. The key format and payload of §5, the pure verifier of §6.2 with its reason codes, and the trusted keys of §6.1 (production list, committed test key pair, the unit test that the production list excludes the test key, and the real-`veytor-ee` test of §6.1 that a test-signed key is rejected).
2. The key reading and the license selection of §6.3, the state of an organization from the injectable clock, and the startup and expiry logs of §6.6 (captured-log tests: no key, no segment, no rejected payload in any log line).
3. The `LicenseGate` seam in `Extensions` (A3): the Community implementation and the Enterprise one, composed by `veytor-ee` and `veytor-ee-test`.
4. `license.read` in the matrix (§7.1), `GET /v1/license` (§7.2) in both builds, `Me.enterprise_modules` (§7.3), the OpenAPI document and the generated types, the cross-tenant proptest and the edition parity transcript over the new operation (the license fields normalized).
5. `veytor-license keygen`, `issue`, and `inspect` (§5.3), and `bootstrap --org-id` (§7.5).
6. The E2E harness (A5): the Enterprise E2E server runs the example `phone_ee`, which trusts only the committed test public key, as `veytor-ee-test` does (`veytor-ee-test` itself runs in the parity and integration tests), with committed fixture licenses for every Enterprise E2E organization (all modules, `expires_at` in 2099), plus, per project, one organization with an expired license and one whose license lacks `white_label_rpo`, each bootstrapped with `--org-id`; one committed tampered key in the list, so `rejected_keys` is not empty; a script regenerates the fixtures with `veytor-license issue`. Existing E2E scenarios keep passing.
7. **Proof (epic gate, part 1):** the verifier and gate proptests P1 to P7 (§10).

### S2. Graceful fallback: the effective edition, module gates, and the differential proof (backend; full gate; depends on S1)

1. `Me.edition` reports the effective edition (§6.4); `GET /v1/edition` follows §6.4 when it is on `main` (ATS-001 S11a).
2. The `client_reviewer` rules of §6.5 in both builds: grants refused with `403 enterprise-feature` when `white_label_rpo` is not allowed; existing memberships inert (API tests seed one by SQL in the Community build and in an unlicensed, an expired, and a module-less organization of `veytor-ee-test`, and prove no access, `404` on the unit's resources, no unmasked value, and `403` on `GET /v1/users` and `GET /v1/roles` for a user whose only memberships are `client_reviewer`; the same membership works and is masked once the license is valid). The SSO callback gate of §6.5 belongs here too, with a clock test: start a flow while valid, cross `expires_at`, call the callback, and assert no provider exchange and no session.
3. Runtime expiry: on the injectable clock, a request one second before `expires_at` gets the Enterprise behaviour and one at `expires_at` the Community behaviour, in one process, with no restart; `license.expired` is logged once.
4. The `x-enterprise-module` extension on every Enterprise operation on `main`, the gate on every Enterprise `Extensions` implementation and Enterprise job on `main`, the registry of them, and the coverage test of §6.5 with its independently derived inventory.
5. `docs/deployment/enterprise-license.md`: setting the variable, several organizations, renewal, what happens at expiry, the offline guarantee, and the threat model of §6.7 in operator terms, including that a license key is not a secret, that logs and API responses never contain it, and that it works on any install with the same `org_id`.
6. **Proof (epic gate, part 2):** the differential tests D1 and D2 (§10).

### S3. `/settings/license` and module-aware Enterprise UI (frontend; full gate; depends on S1 only)

1. **`/settings/license`** (`license.read`; in the settings sub-navigation for holders of it, in both builds). It shows:
   - the effective edition and the state as a status banner: `valid` (success), `valid` with `expires_soon` (warning, with the date), `expired` ("Enterprise features have been off since <date>; every Community Edition feature keeps working"), `absent` (how to set `VEYTOR_LICENSE_KEY` and restart, with a link to the deployment guide), `community_build` (this server is the Community Edition; Enterprise features need the Enterprise build and a license);
   - for a license: the licensee, the license ID (with a copy button), the tier, the issue and expiry dates (`Intl`, in the user's locale and time zone), and the seats used of the maximum, with a warning when `over_seat_limit`;
   - the five modules of §6.5 with their translated names, each marked on or off (`active_modules`), and the unsupported module names as "not supported by this version";
   - a test license badge when `test_license`;
   - a warning naming the count and reasons of `rejected_keys`, when any.
2. **Module-aware UI.** One helper, `hasEnterpriseModule(me, module)`, decides every Enterprise affordance from `Me.enterprise_modules`. The invite and access dialogs offer `client_reviewer` only with `white_label_rpo`; the roles page marks `client_reviewer` as Enterprise and, without the module, inactive; the Team page marks an inert `client_reviewer` membership inactive, also from `Me.enterprise_modules` (no API field, so S3 needs S1 only). Enterprise pages of other epics use the same helper when they land (ATS-001 S11b with `sso_saml`).
3. A member, or any user without `license.read`, does not see the entry, and opening the URL shows the translated `403` page.
4. Playwright E2E (`frontend/e2e/license.spec.ts`), in `en-US` and `pt-BR`, Light and Dark: on the Enterprise server, an owner of the fully licensed organization sees `valid`, the tier, the dates, the seats, every module on, the test license badge, and the rejected key warning; an owner of the expired organization sees the expired banner and is not offered `client_reviewer` when inviting; an owner of the organization without `white_label_rpo` sees that module off; a member gets the `403` page. On the Community server, an owner sees `community_build`.

## 10. Verification gate

Every slice passes the repository gate (`.claude/skills/verify/SKILL.md`) on its final commit, plus `cargo deny check licenses bans sources`. No slice adds a crate; `ring` and `base64` become direct dependencies of `ats-ee` at the versions already locked, which the CTO confirms before S1 lands.

Gate mode: every slice runs the full gate. A backend slice without pages still changes `frontend/` through the regenerated API types.

**Property tests (S1, `crates/ats-ee`; the epic's first gate item).** A valid fixture key is signed with the test key pair for the strategies below.

- **P1 Tampered keys.** For any edit of a valid key's canonical (trimmed) text (flip, insert, or delete any byte at any position; truncate; append or insert any non-whitespace byte, or whitespace inside the key; swap or duplicate segments; add padding; change letter case), `verify` returns an error, and the gate's state for every organization equals its state without that key. A comma separates keys (§6.3): when an added comma leaves the whole key as one entry, the gate's state equals its state with that key.
- **P1b Trimming.** Leading and trailing whitespace around a valid key does not change the result; whitespace inside it gives `malformed`.
- **P2 Malformed input.** For any string (arbitrary Unicode and bytes up to 16 KiB, and strings shaped like keys with random segments), `verify` returns an error and never panics.
- **P3 Foreign signers.** For any payload signed by any key pair other than a trusted one, including a valid payload with a real `org_id`, `verify` returns `bad_signature`.
- **P4 Expiry.** For any verified license and any `now`: `now >= expires_at` gives `expired`, `community` effective edition, and no allowed module; `now < expires_at` gives `valid`, and exactly the known `enabled_modules` are allowed.
- **P5 Organization binding.** A license never allows any module, nor reports `valid`, for any organization other than its `org_id`.
- **P6 Mixed lists.** For any list of keys mixing valid, expired, tampered, malformed, and foreign-signer keys for several organizations, each organization's state, allowed modules, and applying license, and the rejected positions, equal the expectations **derived from the fixture labels** the generator attached to each key (its organization, its term, whether it is meant to verify), including the renewal tie order of §6.3 (latest `expires_at`, then `issued_at`, then greatest `license_id`), never from the implementation's own selection.
- **P7 Signed invalid payloads.** For any payload signed by the trusted test key that breaks a §5.2 rule (a missing member, a wrong type or range, a duplicate or malformed module, `expires_at` not later than `issued_at`, invalid JSON), `verify` returns `invalid_payload`.

**Differential tests (S2; the epic's second gate item).**

- **D1 Community build with zero Enterprise code.** `cargo nextest run --workspace --exclude ats-ee --no-default-features` builds and passes every core test, and the existing boundary test proves no Community package depends on `ats-ee`, directly or transitively, and no Community source names `ats_ee`. The Community `LicenseGate` unit tests run in that job.
- **D2 Fallback equals Community.** The edition parity scenario runs against `ats-api` and against `veytor-ee-test` with (a) no key, (b) only a tampered key, (c) an expired license for the scenario's organization, and (d) a valid license for another organization. All five transcripts are identical **with no normalization**, `Me.edition` included, except `GET /v1/license` (its `build`, `state`, `license`, and `rejected_keys` normalized) and, in run (d) only, `GET /v1/edition` (its `edition` field normalized, or the route left out of that run): that route is install-wide by design (§6.4), so it answers `enterprise` once any organization of the install has a valid license, while `ats-api` answers `community`. A sixth run with a valid license for the scenario's organization matches the committed transcript under today's normalization of `Me.edition`, extended to `Me.enterprise_modules`.

**Integration tests (S2).** The `client_reviewer` and runtime expiry tests of S2 items 2 and 3, and the coverage test of §6.5.

**E2E (S3).** `frontend/e2e/license.spec.ts` as in S3 item 4.

## 11. Decisions

### 11.1 Board items

No decision blocks a slice. One human-only action is needed before the first Enterprise release, not before any slice:

- **The production signing key.** A Board member generates the vendor's Ed25519 key pair offline with `veytor-license keygen` (S1), keeps the private key outside every system the agents reach, and gives the public half for the production list (a one-line change in `crates/ats-ee`, a Class B pull request). Until then the production list is empty, so `veytor-ee` treats every key as `bad_signature` and runs as the Community Edition, which is the safe default.

### 11.2 Architecture decisions for the CTO (ADR, amending ADR 0003 §5)

| ID | Decision | Recommendation | Slices |
| :--- | :--- | :--- | :--- |
| A1 | Cryptography and encodings: the Ed25519 primitive, strict canonical base64url, and the signed message. | `ring::signature::ED25519` to verify and `Ed25519KeyPair` (PKCS#8) to sign, `base64`'s URL-safe no-padding engine with canonical decoding, signing the prefix plus the encoded payload; no new crate. | S1 |
| A2 | Trusted keys and test builds: where the production list lives, the committed test key pair, the `veytor-ee-test` and `veytor-license` binary targets, and how a release builds only `veytor-ee`. | Constants in `crates/ats-ee/src/license/keys.rs`; the test pair in `crates/ats-ee/tests/fixtures/`; trust chosen by each binary's `main`, never by a feature flag (so `--all-features` cannot make `veytor-ee` trust the test key) or by configuration. | S1 |
| A3 | The seam: `LicenseGate` in `Extensions` (`status(organization, now)`, `allows(organization, module, now)`), how `AuthContext` exposes the effective edition and modules to handlers once per request, and `Me.edition` becoming the effective edition. | A trait object in `Extensions`, resolved once when `AuthContext` is built, read through `AuthContext::enterprise_module(module)`; the Community implementation in `ats-core`. | S1, S2 |
| A4 | Inert `client_reviewer` memberships in both builds: where `AuthContext` drops them, and how the Team page still lists them. | Filter at the membership load used for authorization, keeping "no memberships" apart from "all inert" so the `member` row's organization permissions are not granted to a user whose memberships were all dropped; the team listing reads the stored rows, and the Team page marks an inert one inactive from `Me.enterprise_modules` (§9 S3). | S2 |
| A5 | The E2E and parity harness: fixed organization IDs through `bootstrap --org-id`, the committed fixture licenses and their regeneration script, and the parity runner's five-server differential. | Fixture keys in `frontend/e2e/fixtures/licenses.ts` generated from `crates/ats-ee/tests/fixtures/`; the parity runner gives each server a fresh database. | S1, S2 |

This spec is security-sensitive: it adds cryptographic verification, a commercial boundary in `crates/ats-ee`, a permission, and an authorization change for `client_reviewer`. Its pull request gets the one adversarial pass before any code.

### 11.3 Made in this spec (product)

- **P1 Fail open to Community, never closed.** A bad or missing license costs Enterprise features only. The server starts, sessions continue, data stays.
- **P2 A license binds one organization.** `org_id` is the binding, so one key cannot license every organization of a multi-organization install; several keys can be configured for an install that hosts several licensed organizations.
- **P3 Seats are informative in v1.** The page warns over the limit; nothing is refused, because refusing invitations or sign-ins would be the intrusive behaviour the epic rules out. Enforcement is Phase 2.
- **P4 Keys come from configuration, read at startup.** No upload and no hot reload in v1.
- **P5 Unknown modules are kept, not rejected.** A newer license on an older server works for the modules this server knows, and the page lists the rest as unsupported.
- **P6 Every Enterprise feature has one module or the base.** Later epics name their module from §6.5; a new module needs an amendment of this spec.

### 11.4 Assumptions on unmerged contracts

| Contract relied on | Delivered by | What this spec needs from it |
| :--- | :--- | :--- |
| `GET /v1/edition`, the SSO configuration routes, `POST /v1/auth/sso/start` | ATS-001 S11a (OIDC Single Sign-On API) | If S11a lands first, S2 gates its routes and the callback with `sso_saml` and switches `GET /v1/edition` to §6.4. If S2 lands first, S11a carries `x-enterprise-module: sso_saml`, passes the coverage test, and implements `GET /v1/edition` as §6.4 says. |
| The `OutcomeLedger` extension, the ledger routes, and the white-label Shortlist Room | ATS-013 S5 (`docs/specs/autopilot-shortlist-room.md`, pull request #84) | Its §6.8 already says the ATS-022 gate decides once it lands; whichever lands second wires `outcome_ledger` and `white_label_rpo` as §6.5 says. |
| The digital onboarding seam | ATS-015 (`docs/specs/offers-and-onboarding.md`, pull request #79) | Its Enterprise routes carry `x-enterprise-module: enterprise_country_packs`. |
| The AI interview room seam | ATS-010 S3 (`docs/specs/interviews-ai-interviewer-and-copilot.md`, pull request #82) | Its Enterprise routes carry `x-enterprise-module: base`. |

None of these blocks a slice of this epic: the coverage test enforces the rule on whatever is on `main` when each slice runs.

## 12. Phase 2

- Seat enforcement (refusing invitations above `max_seats`, with an owner override).
- Entering or replacing the key from `/settings/license`, stored encrypted, and reloading it without a restart.
- `VEYTOR_LICENSE_KEY_FILE` for keys mounted as files.
- Email reminders to owners before expiry, and a grace period after it.
- SAML under `sso_saml`, and the first `advanced_compliance_exports` feature.
- A signed revocation list shipped with releases.
- Per-module expiry dates and trial licenses.

## 13. Glossary additions

See `GLOSSARY.md`, section "Enterprise licensing".
