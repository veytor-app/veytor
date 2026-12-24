# Configuration: identity and screening keys

This page documents `IDENTITY_DIGEST_KEY` (ADR 0010 section 2) and
`SCREENING_HASH_KEY` (ADR 0018 A6), and lists the other screening messaging settings. The database roles are on `database.md`; the other variables are read by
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

## Live pipeline boards

Set `PIPELINE_CURSOR_KEY` on every API instance to the same 32 random bytes encoded
as unpadded base64url. Generate it in your secret manager. The API rejects missing
or malformed keys. To rotate, install the new value on all instances and set
`PIPELINE_CURSOR_PREVIOUS_KEY` to the old value for one hour. Remove the previous
key after that hour. Only the current key seals new cursors.

For the pipeline events route, use HTTP/2 or HTTP/3 toward the browser, forward
cookies and `Last-Event-ID`, and disable caching, buffering and automatic retries.
Use `proxy_buffering off` in nginx or `flush_interval -1` in Caddy. Allow at least
60 seconds of upstream read time. The stream sends a keep-alive every 15 seconds,
rechecks authorization every 30 seconds and reconnects after 15 minutes.

Each API instance counts streams independently. The settings below share the
prefix `VEYTOR_PIPELINE_LIVE_MAX_STREAMS_PER_`.

| Suffix | Default |
| --- | ---: |
| `SESSION` | 5 |
| `USER` | 10 |
| `ORGANIZATION` | 500 |
| `INSTANCE` | 5,000 |

At capacity the API returns HTTP 429 with `Retry-After: 10`. The board polls every
15 seconds during interruptions. A subscriber queue holds up to 256 frames or
256 KiB. Overflow forces a board resync. Reserve one extra database connection
per instance for the poller.

Add `pipeline_live=debug` to `RUST_LOG` to collect the per-instance gauges
`open_streams` and `horizon_lag_seconds` from the structured logs. The latter
measures the age of the oldest committed event still waiting for an earlier
transaction. At three seconds of lag or three seconds without a successful poll,
boards enter delayed mode. Check long-running writing transactions and poller
connectivity before increasing stream limits.

## Webhooks

Signed webhooks need `SECRETS_ENCRYPTION_KEYS`: without it, creating an endpoint or rotating its
secret fails with `503 encryption-not-configured`. The worker sends the requests, so its network
decides what an endpoint can reach. An unreadable value stops the process at startup.

| Variable | Default | Meaning |
| :--- | :--- | :--- |
| `WEBHOOK_ALLOW_HTTP` | `false` | `true` also accepts `http` endpoint URLs. |
| `WEBHOOK_ALLOWED_CIDRS` | empty | Comma-separated blocks of non-public addresses that endpoints may use, such as intranet services. |
| `WEBHOOK_DENIED_CIDRS` | empty | Comma-separated blocks that are always refused, even when public. It wins over the allowed list. |

Veytor also refuses an endpoint on the host and port of `PUBLIC_ORIGIN`. It cannot know every
service your network exposes: list the ones the worker can reach in `WEBHOOK_DENIED_CIDRS`.

## Reverse proxy paths

The web app and the API share one origin (ADR 0003 section 3). In production, the reverse proxy
serves the app and forwards these paths to the API:

| Path | Match |
| :--- | :--- |
| `/v1` | The path and everything under it. |
| `/healthz` | Exactly. |
| `/readyz` | Exactly. |
| `/openapi.json` | Exactly. |
| `/mcp` | Exactly. This is the MCP endpoint. |

Forward `Origin`, `Authorization`, `Cookie` and `Set-Cookie` unchanged: the API checks the `Origin`
the browser sent, and the session cookie must not be rewritten.

## Screening hash key

`SCREENING_HASH_KEY` holds 32 independent random bytes encoded in standard base64
(ADR 0018 A6). Provision and back it up through secret management before storing
messaging account secrets. The API refuses account-secret writes when the key
is absent. An invalid encoding or length is a startup configuration error.

The first configured API records a keyed check in the database. Subsequent
starts with a different key fail. Keep the key stable across encryption-key
rotation and database restores: replacing it in place would invalidate the
cross-organization app-secret ownership check. Use a distinct key from the
identity digest, encryption, page-token, and provider keys.

## Screening messaging settings

| Variable | Value |
| :--- | :--- |
| `SCREENING_PAGE_TOKEN_KEY` | 32 independent random bytes encoded in standard base64, for the tokens of the candidate's screening link and choice buttons. Unset: screening messaging is not configured. An invalid value is a startup configuration error. |
| `SCREENING_REPLY_DAYS` | Days a candidate has to reply before the session expires: 1 to 30, default 7. |
| `SCREENING_TURN_DEBOUNCE_SECONDS` | Seconds the next question waits for further messages of the same answer: 0 to 60, default 10. |

The WhatsApp channel and its settings `WHATSAPP_GRAPH_BASE_URL` and `WHATSAPP_MEDIA_HOSTS` are on [Screening over WhatsApp](messaging.md).

## Postal codes and distance

An application shows the distance from the candidate to the job when both have a postal code and
Veytor knows where the codes are. No postal code data ships with Veytor: you supply the file.

| Variable | Default | Meaning |
| --- | --- | --- |
| `POSTAL_CODES_PATH` | unset | A postal code file in the GeoNames format. Unset: every distance is unknown, and nothing else changes. |

- **Source.** Download the postal code files from
  <https://download.geonames.org/export/zip/>: one country (`US.zip`, `BR.zip`, and so on) or
  `allCountries.zip`. Unpack it and point `POSTAL_CODES_PATH` at the `.txt` file. To cover several
  countries, concatenate their files.
- **License.** GeoNames data is licensed under
  [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Credit GeoNames
  (<https://www.geonames.org/>) where your installation credits third-party data.
- **Loading.** The API reads the file once, at startup, and keeps only the country, the postal code
  and the coordinates in memory. A configured file that cannot be read stops the startup. Restart
  the API to load a new file.
- **Matching.** A code is matched in the form its country stores it: the first five digits of a US
  ZIP code, a Brazilian CEP as `NNNNN-NNN`, and uppercase with single spaces elsewhere. When a
  file repeats a code, its first row counts.

The distance is a straight line between the two centroids, not a travel distance. It is shown to
people and never used in a score.

## License key

Only the Enterprise build (`veytor-ee`) reads a license.

| Variable | Value |
| :--- | :--- |
| `VEYTOR_LICENSE_KEY` | One or more license keys, separated by commas. Unset or empty: no organization has a license. |

Set it in the server's environment and restart the server. **Settings > License** shows what each organization's license allows and which keys were rejected. A rejected key never stops the server from starting.
