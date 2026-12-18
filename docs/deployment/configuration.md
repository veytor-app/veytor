# Configuration: the identity digest key

This page documents `IDENTITY_DIGEST_KEY`. It follows ADR 0010 section 2 (candidate identity keys
and their keyed digests). The database roles are on `database.md`; the other variables are read by
`ApiConfig` and `DatabaseSettings` in the code.

## What the key is for

A candidate's person tax ID (a CPF, for example) is never stored. Veytor stores its kind and a
keyed digest. A portal link or session records which email or phone it proved the same way, so a
correction or removal of that email or phone ends the credential of whoever held it. A plain hash
would not do: a CPF has about 10^9 values, so a leaked unkeyed hash is a lookup table. The digest is
HMAC-SHA-256 under a key derived for each organization from `IDENTITY_DIGEST_KEY` and a label for
each use, so an organization cannot compare digests with another's and a digest made for one
purpose cannot stand in for another.

## The variable

| Variable | Value | Required |
| :--- | :--- | :--- |
| `IDENTITY_DIGEST_KEY` | 32 random bytes, base64 (standard alphabet) | Yes: the API refuses to start without a valid one |

Generate one, once per installation, and keep it with the other secrets of the deployment (a secret
store, never the repository or an image):

```bash
openssl rand -base64 32
```

Set the same value for every process of the installation: the API, which runs the job workers in
the same process, and every command that computes an identity digest. A process that does not hold
the right key never starts work.

The example compose files and the development setup of a deployment must generate a key the same
way. This repository ships no compose file; the one a deployment keeps must set the variable.

## How a wrong key is caught

The first process that starts after the migration writes `identity_key_check`, a one-row table that
holds a keyed digest of a constant, never the key. Every later start compares it in constant time and
refuses to run on a mismatch, with the message `IDENTITY_DIGEST_KEY is not the key this database
was first started with`. Two processes that start at the same moment converge on one value (the
first write wins; the other reads it back). The API, every worker, and every command-line task that
computes a digest get their key from one function, `DigestKeys::load`, so a key of the right length
that is not the one that made the stored digests can never compute new digests next to the old ones:
it could make an existing tax ID look free, or hide a phone number from erasure.

The check needs the migrated database. With `VEYTOR_MIGRATE_ON_START=false`, run `ats-api migrate`
before you start the API.

## Rotation and loss

**There is no rotation in this release.** A tax ID digest cannot be rewritten from the digest alone,
so changing the key is a break-glass operation:

- every tax ID digest stops matching, so tax ID uniqueness is void until staff enter the IDs again;
- the digests of open portal links and sessions are discarded, which signs every candidate out;
- `identity_key_check` must be cleared by the operator before the new key can start.

Keep a backup of the key with the database backups. A database restored without its key cannot be
started with another one for the reasons above.

## Upgrading an installation

The migration `20261225000000_candidate_identity_keys.sql`:

- deletes every portal link and session that is open when it runs (a session lives two hours at
  most), so candidates sign in again once;
- refuses to run when a business unit holds one phone number on two candidates that are not
  anonymized. It names the unit and the count, never a number. Find the rows with:

  ```sql
  SELECT phone, count(*) FROM candidates
  WHERE business_unit_id = '<unit>' AND anonymized_at IS NULL AND phone IS NOT NULL
  GROUP BY phone HAVING count(*) > 1;
  ```

  Clear or correct the phone on all but one of them, then migrate again.

Drain, then migrate, then start the new version: the old version cannot read the new
`portal_links` and `portal_sessions` columns.

## Privacy notice delivery origins

The API binds each queued candidate privacy notice to its configured `PUBLIC_ORIGIN`.
Workers use that origin for the sign-in link and the notice even when a different
API instance claims the job or recovers it in the sweep.

A worker accepts its own public origin by default. If deployments with different
public origins share a queue, set `PRIVACY_NOTICE_TRUSTED_ORIGINS` on each to the
comma-separated list of other canonical origins authorized to issue those links.
Each entry is an HTTP or HTTPS origin with a host and optional port. The variable
does not change the API's CSRF origin.

A notice with a missing, invalid, or untrusted binding stays owed. Staff can
record delivery through another channel. A contact correction that creates a
new attempt binds the public origin configured on the API that handles the write.

Before upgrading a deployment with existing candidates, set
`PRIVACY_NOTICE_RECOVERY_ORIGIN` to the same canonical public origin on each
API instance sharing the job queue. Each instance must serve that origin or
include it in `PRIVACY_NOTICE_TRUSTED_ORIGINS`. The daily sweep uses this setting
to create a fresh attempt for notices marked for redelivery by the migration.
It uses the candidate's current email and preserves the original deadline. If
recovery is unconfigured or the origin is invalid or untrusted, the notices
stay pending and the sweep logs a configuration warning.

## SSO issuers on private addresses

`SSO_ALLOW_PRIVATE_ISSUERS` (default `false`) lets the Enterprise SSO client reach an identity
provider on a private or loopback address, for development, end-to-end tests, and self-hosted
internal identity providers. Without it, every URL the API fetches for SSO (discovery, JWKS,
token, and UserInfo) must be `https` and must not resolve to a loopback, private, link-local,
shared, or unspecified address; a host given as an IP literal goes through the same check, and
`http` is accepted for loopback hosts only.

Set it to `true` only when the issuer is such a provider: with it on, a configured issuer can make
the API call internal hosts (spec §9.2.5, P15). The API logs a warning at start when it is on.
