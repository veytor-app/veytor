# Configuration

The API reads its settings from environment variables when it starts. This page covers the settings
it cannot start without, those that a switched-on feature requires, and the optional settings of
the features below. An empty value counts as unset. When a setting is missing or invalid, the API
stops and names the variable, without printing its value. Database roles and connection limits are
on [database.md](database.md).

Before you install or update, read the [v1 release notes](../releases/v1.md). For a new
installation, follow [Install Veytor](install.md).

## Always required

| Variable | Format | Details |
| :--- | :--- | :--- |
| `DATABASE_URL` | A PostgreSQL connection URL that starts with `postgres://` or `postgresql://` | [Database URL](#database-url) |
| `IDENTITY_DIGEST_KEY` | 32 random bytes in standard base64, with padding | [Identity digest key](#identity-digest-key) |
| `SPAM_NETWORK_KEY` | At least 32 random bytes in standard base64 | [Spam network key](#spam-network-key) |
| `PIPELINE_CURSOR_KEY` | 32 random bytes in base64url, without padding | [Pipeline cursor key](#pipeline-cursor-key) |
| `OFFER_LINK_KEY` | 32 random bytes in base64url, without padding | [Offer link key](#offer-link-key) |
| `INTERVIEW_LINK_KEY` | 32 random bytes in base64url, without padding; optional | [Interview link key](#interview-link-key) |
| `SCHEDULING_LINK_KEY` | 32 random bytes in base64url, without padding | [Scheduling link key](#scheduling-link-key) |
| `TALENT_SEARCH_CURSOR_KEY` | 32 random bytes in base64url, without padding | [Talent pool](#talent-pool) |

`PUBLIC_ORIGIN` does not stop the startup when it is unset, but a deployment needs it: set it to
the origin that serves the app and the API, such as `https://ats.example.com`. Without it, the API
rejects every `POST`, `PUT`, `PATCH`, and `DELETE` request that does not use an API key.

## Database URL

`DATABASE_URL` names the database and the role the API and its job workers connect as, for example
`postgres://talvoro_api:<password>@db.internal:5432/veytor`. `ats-api migrate` also requires it.
See [database.md](database.md) for the roles.

## Pipeline cursor key

`PIPELINE_CURSOR_KEY` seals the cursors of the live pipeline boards. It is required, even if nobody
opens a board. It holds 32 random bytes encoded as base64url **without padding** (43 characters).
Set the same value on every API instance.

Generate it, and keep it in the secret store of the deployment:

```bash
openssl rand -base64 32 | tr '+/' '-_' | tr -d '='
```

The encoding differs from that of [`IDENTITY_DIGEST_KEY`](#identity-digest-key), which takes
standard base64 **with** padding. A value made for one can be refused by the other, so use the
command of each key and do not reuse one value for both.

To replace this key, follow the rotation steps in [Live pipeline boards](#live-pipeline-boards).

## Offer link key

`OFFER_LINK_KEY` derives the links that candidates open to read and answer an offer. It is
required, even if nobody sends an offer. It holds 32 random bytes encoded as base64url **without
padding** (43 characters). Set the same value on every API instance. Generate it as the pipeline
cursor key above, and keep it in the secret store of the deployment. Do not reuse another key's
value.

Rotating this key ends every open offer link and onboarding link. There is no previous-key
setting: after a rotation, staff send or share each open offer again.

## Interview link key

`INTERVIEW_LINK_KEY` derives the links that candidates open to enter an AI interview room. It is
optional: without it, no link opens the room. It holds 32 random bytes encoded as base64url
**without padding** (43 characters). Set the same value on every API instance, generate it as
the pipeline cursor key above, and do not reuse another key's value. A value in any other form
stops the API at startup. Rotating this key ends every open interview link.

## Scheduling link key

`SCHEDULING_LINK_KEY` derives the links that candidates open to see and, later, book an interview.
It is required, even if nobody schedules one. It holds 32 random bytes encoded as base64url
**without padding** (43 characters). Set the same value on every API instance. Generate it as the
pipeline cursor key above, and keep it in the secret store of the deployment. Do not reuse another
key's value.

Rotating this key ends every open scheduling link. There is no previous-key setting: after a
rotation, staff send or share each open link again.

The link is never stored: the database, the logs, and the exports do not hold it. A staff share
answers it once, and anyone who holds it can use it.

The invitation email is delivered at least once: a send whose result is lost is repeated with the
same idempotency key, which a provider that honours it uses to drop the second message. At most 5
attempts are made for each send or resend.

A correction of a candidate's email ends the links sent to the old address. It does not change a
booked interview's calendar event, so the old address stays an attendee of that event until the
interview is rescheduled or cancelled.

A booking reads the interviewers' free and busy times once, just before it is stored. An event an
interviewer adds in their own calendar between that read and the write of the interview to that
calendar is not seen, and the calendar then holds two events at once. Veytor never books two of its
own interviews over each other.

## Spam network key

`SPAM_NETWORK_KEY` keys the network marks of the suspected spam detector. It is required. Generate
it with `openssl rand -base64 32`, set the same value on every API instance, and keep it in the
secret store of the deployment. The API refuses to start when it is missing, shorter than 32 bytes,
or the same value as `IDENTITY_DIGEST_KEY`. Workers do not need it.

For each public submission the API stores a mark: a keyed digest of the organization, the business
unit, the network prefix of the client address (IPv4 `/24`, IPv6 `/48`), and the UTC date. Neither
the address nor the prefix is stored or logged.

To rotate it, restart every instance with the new value. Marks made under the old key stop matching
new ones, so a burst that spans the rotation may go unnoticed for the rest of that day.

A mark is not read once it is 72 hours old. An hourly job deletes it, so on time it is gone at most
73 hours after it was written; when the job is late, the bound is 72 hours plus the delay. A mark is
also deleted with its submission.

## Required by a feature

Storage and email are off while `STORAGE_BACKEND` and `EMAIL_BACKEND` are unset. The
[LLM provider](#llm-provider) differs: an organization can use credentials it stored itself while
`LLM_PROVIDER` is unset. After you set `STORAGE_BACKEND`, `EMAIL_BACKEND`, or `LLM_PROVIDER`, a
missing or invalid value below stops the startup.

### Assessment links

Set `ASSESSMENT_LINK_KEY` to 32 random bytes encoded as base64url without padding.
Use the same key on every instance. An invalid value prevents startup. Without
the key, the runner and staff send, resend and share return `503 service-unavailable`.
Pending invitations and assessment automations wait without using an attempt.
Staff can still read, cancel and void submissions.

In 1.1.0 the timer runs during an update. The deadline stays fixed. If the
cutoff passes while the server is stopped, recovery scores the saved answers
as a timed-out attempt. Staff can void that result and send a new assessment.

A changed key ends every open link. The drawer keeps its last delivery state.
Resend or share a new link for each open submission. A started deadline stays
fixed. Serve the runner HTML with `Cache-Control: private, no-store` and exclude
it from service worker navigation caches.

Invitation retries reuse the same link and delivery identity. A transport
without deduplication can deliver duplicates within the five-attempt limit.
A correction or erasure can race a provider handoff already in progress.
Verification rejects the old link after the change commits.

### Protected assessment queues

Version 1.1.0 does not support serving the protected layout. Only stage-entry
and assessment jobs run there. Use one or two database roles and leave these
three variables unset. The other jobs, retention and erasure included, do not
run in that layout, and the server logs an error at startup that says so. Its
workers share the API's pool (`VEYTOR_DB_MAX_CONNECTIONS`), not the workers'
pool.

For a protected installation, set all three variables on each serving process.
Use the installation and the producer generation approved for its database login.

| Variable | Value |
| :--- | :--- |
| `VEYTOR_QUEUE_INSTALLATION_ID` | Installation UUID |
| `VEYTOR_QUEUE_PRODUCER_GENERATION` | Producer generation UUID |
| `VEYTOR_QUEUE_PRODUCER_KEY` | 32 random bytes encoded as base64url without padding |

Keep the producer key separate from `ASSESSMENT_LINK_KEY`. The queue settings
remain required when staff disable candidate links. Leave all three unset on
a tenant-schema-only deployment.

For an upgrade, stop serving and apply the protected assessment queue upgrade
as the migration owner. The existing approval still covers stage-entry work.
Registration of the four assessment queues fails until the operator closes
admission, withdraws the old approval, installs the new grants and bindings,
publishes the new digest locally and to the independent authority, reconciles
it there and reopens admission. Follow the [database grant procedure](database.md).
Legacy assessment tasks remain quarantined until explicitly retired.

Start with `VEYTOR_MIGRATE_ON_START=false` after the migrations. The API checks
the installation and current approval on the serving login and registers all
four queues in one transaction. The sweep runs every five minutes and the
overdue check every minute. A missing link key parks invitation work until
recovery can offer the exact issuance again.

### Object storage

`STORAGE_BACKEND` is `s3` (any S3-compatible service) or `local` (a directory).
Candidate import needs object storage and has no setting of its own.

For interview recordings on S3, configure a bucket lifecycle rule to abort incomplete
multipart uploads after one day. This removes parts left behind if the process crashes
during an upload or all abort attempts fail. The rule applies only to incomplete uploads.

| Variable | Required when | Value |
| :--- | :--- | :--- |
| `INTERVIEW_RECORDING_MAX_BYTES` | Optional | Maximum bytes per staff interview recording, a positive decimal integer up to 9223372036854775807. Defaults to 524288000 (500 MiB). |
| `S3_ENDPOINT` | `STORAGE_BACKEND=s3` | The `http` or `https` URL of the service, without credentials, query, or fragment. |
| `S3_REGION` | `STORAGE_BACKEND=s3` | The region name: letters, digits, and hyphens. |
| `S3_BUCKET` | `STORAGE_BACKEND=s3` | The bucket name. |
| `AWS_ACCESS_KEY_ID` | `STORAGE_BACKEND=s3` | The access key ID. |
| `AWS_SECRET_ACCESS_KEY` | `STORAGE_BACKEND=s3` | The secret access key. |
| `STORAGE_LOCAL_ROOT` | `STORAGE_BACKEND=local` | The absolute path of the directory that holds the objects. |
| `STORAGE_SIGNING_KEY` | `STORAGE_BACKEND=local` | A secret of at least 32 bytes that signs file URLs, for example from `openssl rand -base64 32`. |

With storage on, `VEYTOR_DB_MAX_CONNECTIONS` (default 10) must be at least the upload limit plus
the erasure limit plus the reserved connections (7 with their defaults), or the API does not start.

#### Admission limits

Each API process limits how many public uploads and submission erasures run at once. With more
than one process, an organization can reach its cap on each of them.

| Variable | Default | Value |
| :--- | :--- | :--- |
| `VEYTOR_UPLOAD_LIMIT` | `3` | Uploads that run at once, across all organizations. |
| `VEYTOR_UPLOAD_LIMIT_PER_ORGANIZATION` | `1` | Uploads that one organization runs at once. |
| `VEYTOR_ERASURE_LIMIT` | `3` | Submission erasures that run at once, across all organizations. |
| `VEYTOR_ERASURE_LIMIT_PER_ORGANIZATION` | `1` | Submission erasures that one organization runs at once. |
| `VEYTOR_DB_RESERVED_CONNECTIONS` | `1` | Database connections that uploads and erasures never use. |

With storage on, the API does not start unless every value is positive, each limit is at least twice its
per-organization cap plus one, and `VEYTOR_DB_MAX_CONNECTIONS` is at least the upload limit plus the
erasure limit plus the reserved connections.

A public application that finds no free upload permit waits up to 5 seconds for one. At most 8
wait in a process, 4 of them for one organization. Past that, the answer is a retryable `503`.
Staff resume uploads and inbound email wait the same way in places of their own: at most 4 in a
process, 2 of them for one organization. Submission erasures answer `503` without a wait.

### Email

`EMAIL_BACKEND` is `smtp` or `resend`.

| Variable | Required when | Value |
| :--- | :--- | :--- |
| `EMAIL_FROM` | `EMAIL_BACKEND` is set | The sender: `local@domain` or `Name <local@domain>`. |
| `SMTP_HOST` | `EMAIL_BACKEND=smtp` | The host name or address of the SMTP server. |
| `SMTP_USERNAME` | `EMAIL_BACKEND=smtp` and `SMTP_PASSWORD` is set | The user name. Set both or neither. |
| `SMTP_PASSWORD` | `EMAIL_BACKEND=smtp` and `SMTP_USERNAME` is set | The password. Set both or neither. |
| `RESEND_API_KEY` | `EMAIL_BACKEND=resend` | The Resend API key. |

`SMTP_TLS` is `starttls` (default, port 587), `tls` (port 465), or `none` (port 25, accepted only
for a loopback host). `SMTP_PORT` overrides the port.

### LLM provider

By default, each organization stores its own provider credentials, which requires
[`SECRETS_ENCRYPTION_KEYS`](#stored-secrets), and an organization without them has no LLM
provider. `LLM_CREDENTIALS_FALLBACK` sets this:

| `LLM_CREDENTIALS_FALLBACK` | An organization without stored credentials uses |
| :--- | :--- |
| `none` (default) | Nothing: its AI calls answer as not configured. |
| `env` | The provider set by the variables below. It is meant for single-company self-hosting. |

Any other value stops the startup. `LLM_PROVIDER`, `LLM_MODEL`, `LLM_API_KEY`, `LLM_BASE_URL`, and
`LLM_EMBEDDING_MODEL` serve organizations only with `env`.

`LLM_PROVIDER` is `openai-compatible`, `anthropic`, `gemini`, or `ollama`. The value `fake` is a
test provider and is not for production.

| Variable | Required when | Value |
| :--- | :--- | :--- |
| `LLM_MODEL` | `LLM_PROVIDER` is set | The model name. |
| `LLM_API_KEY` | `LLM_PROVIDER` is `openai-compatible`, `anthropic`, or `gemini` | The API key of the provider. |
| `LLM_EMBEDDING_MODEL` | Never: it is optional | The name of the provider's embedding model. |

Without an embedding model, resumes are still read, but no application gets a match score, and
talent search cannot rank by meaning. Anthropic offers no embeddings. The same holds for an
organization's own configuration in **Settings > AI provider**, where the embedding model is
optional too.

After you change these variables, the applications of open jobs that wait for a score are queued
by an hourly job, at 17 minutes past the hour. Until then they show as pending. A change in
**Settings > AI provider** queues them at once.

`LLM_BASE_URL` optionally replaces the provider's endpoint with another `http` or `https` URL.

`LLM_REQUEST_TIMEOUT_SECS` (default `60`) is how long one request to the provider may take, for
every organization. A call can make up to six requests with waits between them, and a background
task is stopped after 15 minutes. With a value above about `100`, one call with all its retries can
outlast that limit.

`LLM_TRANSCRIPTION_MODEL` (default `whisper-1`) is the model that turns a voice answer into text.
It serves every organization whose provider is `openai-compatible`, also one that stores its own
credentials. The other providers cannot transcribe.

With these variables, a change of provider account behind the same provider, endpoint, and model
label is not detected. An organization that needs it detected stores its own configuration.

### Stored secrets

`SECRETS_ENCRYPTION_KEYS` encrypts the third-party secrets that organizations store, such as model
provider keys and webhook secrets. It is a comma-separated list of `<version>:<key>` entries, where
the version is a number and the key is 32 bytes in standard base64. It is optional until a secret
is stored. From then on, every version that a stored secret uses must stay in the list, or the API
does not start.

## Calendar providers

Interviewers connect their own Google or Microsoft 365 calendar. The deployment registers one
OAuth client with each provider it offers. A provider is offered only when both its client ID and
its client secret are set, and connecting a calendar also needs
[`SECRETS_ENCRYPTION_KEYS`](#stored-secrets) and `PUBLIC_ORIGIN`.

| Variable | Value |
| :--- | :--- |
| `GOOGLE_OAUTH_CLIENT_ID`, `GOOGLE_OAUTH_CLIENT_SECRET` | The Google OAuth client |
| `MICROSOFT_OAUTH_CLIENT_ID`, `MICROSOFT_OAUTH_CLIENT_SECRET` | The Microsoft Entra app registration, for work or school accounts |

Register `<PUBLIC_ORIGIN>/v1/calendar/oauth/callback` as the redirect URI of each client.

| Provider | Scopes the client asks for |
| :--- | :--- |
| Google | `openid`, `email`, `https://www.googleapis.com/auth/calendar.events`, `https://www.googleapis.com/auth/calendar.freebusy` |
| Microsoft | `openid`, `email`, `profile`, `offline_access`, `Calendars.ReadWrite` |

Google treats the calendar scopes as sensitive, so a public client may need Google's
verification. Disconnecting a Google calendar revokes the grant at Google. Microsoft has no
matching endpoint: a user removes the app's access in their Microsoft account.

`GOOGLE_OAUTH_BASE_URL`, `GOOGLE_CALENDAR_BASE_URL`, `MICROSOFT_LOGIN_BASE_URL` and
`MICROSOFT_GRAPH_BASE_URL` replace the provider hosts, for tests. Leave them unset. A value must be `https`, or `http` on a loopback address, else the API does not
start.

## Identity digest key

`IDENTITY_DIGEST_KEY` is described by ADR 0010 section 2.

### What the key is for

A candidate's person tax ID (a CPF, for example) is never stored. Veytor stores its kind and a
keyed digest. A portal link or session records which email or phone it proved the same way, so a
correction or removal of that email or phone ends the credential of whoever held it. A plain hash
would not do: a CPF has about 10^9 values, so a leaked unkeyed hash is a lookup table. The digest is
HMAC-SHA-256 under a key derived for each organization from `IDENTITY_DIGEST_KEY` and a label for
each use, so an organization cannot compare digests with another's and a digest made for one
purpose cannot stand in for another.

### The variable

| Variable | Value | Required |
| :--- | :--- | :--- |
| `IDENTITY_DIGEST_KEY` | 32 random bytes, base64 (standard alphabet, with padding) | Yes: the API refuses to start without a valid one |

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

### How a wrong key is caught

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

### Rotation and loss

**There is no rotation in this release.** A tax ID digest cannot be rewritten from the digest alone,
so changing the key is a break-glass operation:

- every tax ID digest stops matching, so tax ID uniqueness is void until staff enter the IDs again;
- the digests of open portal links and sessions are discarded, which signs every candidate out;
- `identity_key_check` must be cleared by the operator before the new key can start.

Keep a backup of the key too, [apart from the database backups](backup.md#what-belongs-to-one-backup).
A database restored without its key cannot be started with another one for the reasons above.

## Upgrading an installation

Before you start a version that requires them, set [`IDENTITY_DIGEST_KEY`](#identity-digest-key),
[`PIPELINE_CURSOR_KEY`](#pipeline-cursor-key), [`OFFER_LINK_KEY`](#offer-link-key),
[`SCHEDULING_LINK_KEY`](#scheduling-link-key), and
[`TALENT_SEARCH_CURSOR_KEY`](#talent-pool). An installation that lacks one of them does not start.
See also the upgrade notes in [database.md](database.md).

Replace the server and the web app together: the files that your proxy serves must come from the
same release as the server. See [Updating from 1.0.0](install.md#updating-from-100).

The first daily `resumes.recover` run after the upgrade (04:00 UTC) queues every accepted resume
that has no parse, photos included. A Fast Apply resume counts once its submission is confirmed,
and a resume that came under an email address or phone number the candidate no longer has is left
out. Each queued resume whose candidate has an active `ai_scoring` consent is sent to the
organization's LLM provider, which charges for it: one AI call for a PDF or DOCX, and two for a
photo (the text, then the profile). A retry or the repair of an invalid answer adds requests. A
resume without that consent is not sent; it waits for a consent.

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
shared, unspecified, multicast, or other special-purpose or reserved address (AS112 and 6to4
included); a host given as an IP literal goes through the same check, and
`http` is accepted for loopback hosts only.

Set it to `true` only when the issuer is such a provider: with it on, a configured issuer can make
the API call internal hosts (spec §9.2.5, P15). The API logs a warning at start when it is on.

## Live pipeline boards

The boards need [`PIPELINE_CURSOR_KEY`](#pipeline-cursor-key). To rotate it, install the new value on all instances and set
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
| `WEBHOOK_ALLOWED_CIDRS` | empty | Comma-separated blocks of non-public addresses that endpoints may use, such as intranet services. A 6to4 (`2002::/16`) or AS112 (`192.31.196.0/24`, `192.175.48.0/24`) target must be listed here. |
| `WEBHOOK_DENIED_CIDRS` | empty | Comma-separated blocks that are always refused, even when public. It wins over the allowed list. |

Veytor also refuses an endpoint on the host and port of `PUBLIC_ORIGIN`. It cannot know every
service your network exposes: list the ones the worker can reach in `WEBHOOK_DENIED_CIDRS`.

## Google Indexing API

Veytor can tell Google when a job page appears, changes, or goes away. It is off by default.
The worker sends the requests, to `oauth2.googleapis.com` and `indexing.googleapis.com`.

| Variable | Default | Meaning |
| :--- | :--- | :--- |
| `GOOGLE_INDEXING_ENABLED` | `false` | `true` sends the notifications. Another value stops the process at startup. |
| `GOOGLE_INDEXING_SERVICE_ACCOUNT_JSON` | empty | The JSON key file of a Google service account that owns the site in Search Console. Required when enabled; a key that cannot be read stops the process at startup. It never appears in logs or errors. |

It needs `PUBLIC_ORIGIN`: without it, no notification is queued. While the setting is off, the
queued notifications are consumed and nothing is sent, so turning it on later does not send the
earlier changes. A notification that Google cannot take for now, such as over the daily quota, is
tried again for about a day; a refused one is logged and dropped.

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
| `/careers` | The path and everything under it: the public careers pages. |
| `/robots.txt` | Exactly. |
| `/sitemap.xml` | Exactly. |
| `/llms.txt` | Exactly. |
| `/llms-full.txt` | Exactly. |

Forward `Origin`, `Authorization`, `Cookie` and `Set-Cookie` unchanged: the API checks the `Origin`
the browser sent, and the session cookie must not be rewritten.

## Careers pages

The server renders the first HTML of the public careers pages under `/careers/`, so that search
engines and visitors without JavaScript can read them (ADR 0025). It puts them into the
`index.html` of the built web app. Forward the [careers paths](#reverse-proxy-paths) to the server.

| Variable | Default | Meaning |
| --- | --- | --- |
| `WEB_APP_SHELL_PATH` | unset | The absolute path of the built `frontend/dist/client/index.html`, in the directory that your proxy serves. |

- The account that runs the server must be able to read the file. When the file is set but cannot
  be read, or is not the web app's `index.html`, the server does not start.
- The file and the server must come from the same release. After a new build of the web app the
  server loads the file again; when that fails, it keeps the copy it has and logs an error.
- Unset: the server logs a warning, serves the careers pages without scripts, and answers `503`
  for the pages that need the web app, such as the application form.
- Canonical links and structured job data need `PUBLIC_ORIGIN`.
- Other websites cannot show these pages in a frame.
- Forwarding `/sitemap.xml`, `/llms.txt` and `/llms-full.txt` publishes the name of every
  organization that has an open job or a published career site. If the installation has several
  organizations and must not list them together, leave these three paths out of the proxy.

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
| `SCREENING_TURN_DEBOUNCE_SECONDS` | Seconds Veytor waits at least for further messages of the same answer: 0 to 60, default 10. In 1.0.0 the next question can take [up to about a minute more](messaging.md#what-to-expect-in-100). |

The WhatsApp channel and its settings `WHATSAPP_GRAPH_BASE_URL` and `WHATSAPP_MEDIA_HOSTS` are on [Screening over WhatsApp](messaging.md).

## Talent pool

The job workers keep a search profile for each candidate who gave both the talent pool and the AI
scoring consent and has a parsed resume. A change of either consent updates or removes it. The
profile has an embedding only when an LLM provider with embeddings is configured.

- **Backfill.** The first start of a version that changes how profiles are built rebuilds them in
  batches, once per organization.
- **Daily repair.** At 03:30 UTC, the workers refresh the profiles that an earlier version built
  or that have no embedding of the current provider configuration, oldest first and at most
  `TALENT_REPAIR_BATCH` (default 2,000) for each organization, and purge those whose consent ended.
  The refreshes start after the organization's backfill has finished. When the first backfill
  starts in the daily sweep, that day's repair starts no refresh, because the backfill refreshes
  every one of them; it still purges and cleans up. A refresh that fails during the backfill waits
  for the next daily repair.
- **Pace.** With an embedding provider, the backfill and the repair together start at most half of
  `LLM_RATE_PER_MINUTE` (at least 1) refreshes a minute for each organization. The rest of the
  limit stays free for resume parsing and scoring. With the default of 60, 2,000 refreshes take
  about 67 minutes. One repair starts no more than fit in a day at this pace. A consent change or
  a new parsed resume is not paced.
- **Rate limit.** A refresh that the rate limit refuses runs again after the current minute, plus
  a random delay of up to 60 seconds. The largest delay doubles with each further refusal, up to
  one hour. The eighth refusal of one chain ends it, and the daily repair takes the candidate up
  again. These retries are not part of the pace above.

**What a search sends to the LLM provider.** When a provider with embeddings is configured, the
text of a search is sent to it. A text with an email address, a phone number, a LinkedIn profile
URL or a tax ID is refused first, and every other number of two or more digits is removed. A
person's name is not detected: if someone types one, it is sent.

| Variable | Default | Meaning |
| --- | --- | --- |
| `TALENT_REPAIR_BATCH` | `2000` | The most profiles one daily repair of an organization refreshes, and the most it purges. A change of embedding configuration refreshes the pool at this daily rate (100,000 profiles take 50 days at the default), so raise it first to finish sooner. |
| `TALENT_SEARCH_CURSOR_KEY` | required | Seals the page cursors of the talent search. Set the same value on every API instance. |
| `TALENT_SEARCH_CURSOR_KEY_PREVIOUS` | unset | During a rotation, the old key: it opens cursors and never seals one. Remove it after one hour. |
| `TALENT_SEARCH_STATEMENT_TIMEOUT_MS` | `5000` | The longest one search statement may run before the search answers `503`. It also bounds the ranking of a rediscovery run, which is then tried again. |
| `TALENT_AI_AUDIT_ENTRIES_PER_MINUTE_PER_ORG` | `6000` | The AI audit entries the searches of one organization may reserve in a minute, from 200 to 1000000. A search reserves its page size; over the budget it answers `429`. |
| `TALENT_DEDICATED_INDEX_MAX_PER_ORG` | `5` | The dedicated vector indexes one organization can have. `0` registers none. |
| `TALENT_INDEX_EXECUTOR` | `off` | `inprocess` builds and drops the indexes in the API process. Only for a single-role install. |
| `TALENT_INDEX_EXECUTOR_POLL_SECONDS` | `30` | How often the executor looks for work, from 1 to 59. |
| `TALENT_INDEX_DDL_DATABASE_URL` | unset | Secret. Read only by `ats-api talent-index-executor`: the login of the role that owns `talent_profile_embeddings`. |

Generate the cursor key with the command of the [pipeline cursor key](#pipeline-cursor-key), and do
not reuse that key.

## Inbound email

`INBOUND_EMAIL_AUTHSERV_ID` and `INBOUND_EMAIL_NEW_CANDIDATES_PER_HOUR` set up resumes received
by email. See [Inbound email](inbound-email.md).

## Postal codes and distance

An application shows the distance from the candidate to the job when both have a postal code and
Veytor knows where the codes are. No postal code data ships with Veytor: you supply the file.

| Variable | Default | Meaning |
| --- | --- | --- |
| `POSTAL_CODES_PATH` | unset | A postal code file in the GeoNames format. Unset: every distance is unknown, and nothing else changes. |

- **Source.** Download the postal code files from
  <https://download.geonames.org/export/zip/>: one country (`US.zip`, `BR.zip`, and so on) or
  `allCountries.zip`. For Canada, the United Kingdom, and the Netherlands those archives hold only
  the first part of each code, which no full code matches: download `CA_full.csv.zip`,
  `GB_full.csv.zip`, and `NL_full.csv.zip` instead. Unpack it and point `POSTAL_CODES_PATH` at the `.txt` file. To cover several
  countries, concatenate their files.
- **License.** GeoNames data is licensed under
  [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Credit GeoNames
  (<https://www.geonames.org/>) where your installation credits third-party data.
- **Loading.** The API reads the file once, at startup, and keeps only the country, the postal code
  and the coordinates in memory. A configured file that cannot be read, or that holds no usable row, stops the startup. Restart
  the API to load a new file.
- **Matching.** A code is matched in the form its country stores it: the first five digits of a US
  ZIP code, a Brazilian CEP as `NNNNN-NNN`, and uppercase with single spaces elsewhere. When a
  file repeats a code, its first row counts.

The distance is a straight line between the two centroids, not a travel distance. It is shown to
people and never used in a score.

## License key

Only the Enterprise build (`veytor-ee`) reads a license. **Version 1.1.0 rejects every license
key**, so do not set one yet.

| Variable | Value |
| :--- | :--- |
| `VEYTOR_LICENSE_KEY` | One or more license keys, separated by commas. Unset or empty: no organization has a license. |

Set it in the server's environment and restart the server. **Settings > License** shows what each organization's license allows and which keys were rejected. A rejected key never stops the server from starting. Renewal, expiry, and what the check does not stop are in the [Enterprise license guide](enterprise-license.md).

## Stopping the server

On `SIGTERM` (or `Ctrl-C`) the server:

1. stops accepting connections, ends the live board streams, and finishes the open requests;
2. then asks the job workers to stop. Each one finishes the jobs it is running, up to the task timeout of 15 minutes. Until the open requests have finished, the workers still start jobs;
3. then waits for the work that requests started in the background, such as sending an email.

The server sets no overall limit on this. Set the stop timeout of your service manager or container (for example `TimeoutStopSec=` in systemd or `stop_grace_period` in Docker Compose) to **at least 60 seconds**.

A process that is killed earlier leaves this behind:

- **A running job** is picked up again about 30 seconds after its last heartbeat, while it has attempts left. What it had already committed stays, and a call to an outside service that it had already made can be made again.
- **A privacy portal request confirmation or resolution email** that was not yet claimed is sent by the worker later. One that was claimed and had not left is lost.
- **A privacy portal sign-in link** is not sent again. Its send is recorded as `portal.link_send_unknown` after an hour, unless it was already recorded, and the person can ask for a new link.
- **Another email that a request started**, such as a password reset link, is held in memory. Do not count on it being sent later.
