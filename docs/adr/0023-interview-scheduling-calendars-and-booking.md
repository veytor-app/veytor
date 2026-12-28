---
status: proposed
---

# Interview scheduling: calendar providers, booking without double-booking, and the booking link

The spec `docs/specs/interview-scheduling.md` (§11.2) leaves six architecture decisions to an ADR: A1 to A6. This ADR answers them and the points its slices were told to settle here. The spec owns product behaviour and follows this ADR on these contracts. ADR 0003 (`TenantTx`, `SystemTx`, stored secrets), ADR 0007 §1 (guarded writes), ADR 0008 §2 and §3 (transactional enqueue, claims, lock order) and ADR 0010 (contact keys) apply unchanged.

What this ADR says about Google and Microsoft comes from their public documentation, read on 2026-12-27. It has not been tried against a real account.

## Decision

### A1. The calendar provider

- **Place.** The trait is `ats_core::scheduling::calendar::CalendarProvider`, object-safe like `LlmProvider` and `MessagingChannel`. The adapters are in `scheduling/calendar/adapters/{google,microsoft}.rs` and use the shared `reqwest` client, with redirects off. `FakeCalendarProvider` is in `ats-core`'s test support. The mock server is the workspace binary `crates/ats-calendar-mock`, which no release image contains.
- **Deadline.** 5 seconds for one trait call, token refresh included.
- **Access tokens** are kept in memory only, per connection and stored-token version, until 60 seconds before they expire. Concurrent callers of one connection share one refresh.
- **Hosts.** With `GOOGLE_OAUTH_BASE_URL`, `GOOGLE_CALENDAR_BASE_URL`, `MICROSOFT_LOGIN_BASE_URL` and `MICROSOFT_GRAPH_BASE_URL` unset, the adapters use the real hosts (Google's authorization, token, revocation and key endpoints are on several hosts). A value replaces all hosts of its group, with the same paths under it. It must be `https`, or `http` on a loopback address; anything else stops the start.
- **Authorization request.** Google: `access_type=offline` and `prompt=consent`, because Google otherwise returns a refresh token only the first time. Microsoft: the `organizations` authority and `prompt=select_account`. An exchange that returns no refresh token is `exchange_failed`.
- **ID token.** Verified with `ring`, which `ats-core` already uses, so no new dependency. Only `RS256` is accepted. The key set is cached for one hour; an unknown `kid` causes one refetch, at most once a minute per provider. Issuer: Google `https://accounts.google.com` or `accounts.google.com`; Microsoft `<login base>/<tid>/v2.0` of the token's own `tid`, which must not be the tenant of personal accounts.
- **`account_email` is a label, never an identity, and is nullable.** Google `email`; Microsoft `email`, else `preferred_username`, else null. A missing address never fails a connect. Only `sub` (Google), or `tid` and `oid` (Microsoft), are required.
- **Free/busy.**
  - Google `freeBusy.query` on `primary`, Microsoft `getSchedule`. `getSchedule` needs a mailbox address: the adapter reads `owner.address` from `GET /me/calendar` and caches it with the access token.
  - **An error inside a `200` answer is a failure, never "no busy time":** Google's `calendars.<id>.errors`, Microsoft's `error` member of a schedule, and an answer that lacks the calendar that was asked for.
  - Microsoft `free` and `workingElsewhere` are free. Every other status, one we do not know included, is busy.
- **Create.** Every attempt calls `find_event` first, then creates.
  - Google: the event ID is the scheduled event's UUID as 32 lowercase hexadecimal digits, which are all in Google's allowed alphabet. `sendUpdates=all`, `conferenceDataVersion=1`, and the same UUID as `createRequest.requestId`. A `409` leads to `find_event`.
  - Microsoft: `transactionId` is the UUID, and a single-value extended property under one fixed property ID, set in the create, holds it too. `find_event` filters on that property. Requests ask for immutable IDs.
  - `find_event` returns the provider's ID and the join URL. An event whose status is `cancelled` counts as absent.
- **The video link can come later.** Google may answer a create with the conference still `pending`. The sync job then stores `provider_event_id`, keeps the row `pending`, and reads the event again with its normal retries. When the attempts are used up, the row ends `synced` without a link: the event exists. The confirmation waits for that end.
- **Errors.** `invalid_grant` is `NeedsReconnect { token_revoked }`. `invalid_client` and `unauthorized_client` are a fault of the deployment: `Permanent`, logged as an error, and they never mark a user's connection. `429` and `5xx` are `Retryable`.
- **Purge for erasure.** Google: remove the attendees, then delete, both with `sendUpdates=none`. **Microsoft offers no silent way:** Graph sends a notice when an attendee is removed and when a meeting is deleted. The adapter therefore only deletes, so the former attendee gets one cancellation from the interviewer's mailbox. This ADR changes the spec to say so.
- **Revocation.** Google's revocation ends the whole grant of that account for our client, so it could also end the same account's connection in another organization of the deployment. A disconnect revokes at Google only when no other row of `calendar_connections`, in any organization, has that `provider_account_id`; the check runs in a `SystemTx` that returns a boolean. A refused connect never revokes. Microsoft has no matching endpoint: `revoke` does nothing there, and the docs tell the user where to remove the app.

### A2. The connect flow

- **The request row.** `calendar_oauth_requests` (tenant table, forced row-level security): ID, organization, user, session, provider, `lookup_key` (a SHA-256 of the cookie value, unique), the encrypted PKCE verifier, the `revision` of the connection at authorize (null when there was none), `created_at`, `expires_at` (10 minutes) and `used_at`. State and nonce are derived from the cookie value under two domains, as SSO does. **The verifier is not:** the browser holds the cookie, and the spec keeps the verifier on the server. It is encrypted as ADR 0003 §6 says. The daily session cleanup deletes expired rows.
- **The route.** `GET /v1/calendar/oauth/callback`, authenticated by the session cookie. The redirect URI is always `PUBLIC_ORIGIN` plus that path. The cookie is `__Host-veytor_calendar_oauth`; every answer of the callback clears it.
- **The order.** Check the cookie, state, session and expiry, and mark the row used, in one transaction. Exchange the code and verify the ID token and scopes outside any transaction. Then the final store.
- **The final store** is one guarded transaction: the user and session rows `FOR SHARE`, the interviewer lock (A4), then the connection row. It stores only while the session is live, the user is active, and the connection is as it was at authorize (still absent, or still `needs_reconnect` with the same `revision`). Otherwise it stores nothing and redirects with `expired`. So a sign-out, a deactivation or a disconnect during the exchange always wins.
- **`needs_reconnect`** and a rotated refresh token are written only while the row still holds the token that was used, compared by `revision` and by a stored-token counter, `token_version`, that every token write raises.

### A3. The time zone database

- `jiff 0.1` has no constructor that reads only its bundled database, and its default lookup prefers the files of the host. Two hosts could then offer different slots.
- **`jiff-tzdb` becomes a direct dependency of `ats-core`, pinned to exactly `=0.1.10`** (tz database `2026f`, `Unlicense OR MIT`, already in the lock file). `ats_core::scheduling::tz` is the only module that turns a name into a zone: `jiff_tzdb::get(name)`, then `TimeZone::tzif`. An unknown name is `scheduling.time_zone_unknown`.
- Nothing in `scheduling` calls `TimeZone::get`, `TimeZone::system` or SQL `AT TIME ZONE`; a source test checks it. A test compares `jiff_tzdb::VERSION` with the pinned text, so an update is a visible change that reruns the differential test.

### A4. Booking concurrency

- **The interviewer lock** is `pg_advisory_xact_lock(bigint)`. The key is the first 8 bytes, big-endian, of `SHA-256("veytor.interviewer.v1\0" ‖ organization ID ‖ user ID)`. Several locks are taken in ascending order of the key. Two people with the same key would only wait for each other.
- **One order for every transaction of this epic:** candidate, application, link, pool, interviewer locks, connection row, event rows by ascending ID, reminder rows by ascending ID. A transaction leaves out what it does not need and never goes back. The user and session rows of A2 come before the interviewer lock.
- **The clock is read after the last lock.** `now()` is the start of the transaction, so a booking that waited could pass a limit that has gone by. After the last lock the booking reads `clock_timestamp()` once and decides with it: the link's expiry, the minimum notice, the horizon, and that the start is in the future. The repository functions take the reading through one seam that tests replace.
- **Two exclusion constraints on `scheduled_events`,** both `WHERE (status = 'confirmed')`:
  - `(organization_id WITH =, interviewer_user_id WITH =, blocked_range WITH &&)`;
  - `(organization_id WITH =, provider WITH =, provider_account_id WITH =, blocked_range WITH &&)`, which also stops two users who booked into one real calendar one after the other.

  A violation of either (`23P01`) is `409 slot-unavailable`. They need the extension `btree_gist`. It is a trusted extension, so the migration role creates it as it created `btree_gin`.
- **A connection that comes back.** The sync job takes the interviewer lock in its shared form before the event row, both when it claims and when it writes `no_credential`. A reconnect holds the exclusive form while it queues the user's `no_credential` events again. So either the reconnect sees the failed row, or the job sees the new connection. The same write is why a token refused during a reconnect ends nothing: the job reads the connection again under the lock and tries again when one is there.

### A5. The booking link

- **The token** is `base64url(link_id (16 bytes) ‖ link_version (u32, big-endian) ‖ mac (32 bytes))`, without padding. The MAC is `HMAC-SHA256(SCHEDULING_LINK_KEY, "veytor.scheduling-link.v1\0" ‖ link_id ‖ link_version)`. The other uses of the key have their own domains: `veytor.scheduling-recipient.v1\0`, `veytor.scheduling-reminder-destination.v1\0` and `veytor.scheduling-reminder-offer.v1\0`, with the inputs the spec gives. Every variable-length input is preceded by its length as a `u32`.
- **`SCHEDULING_LINK_KEY`** has the format of `OFFER_LINK_KEY` (32 bytes, base64url) and is required at startup from S3 on. The release notes name it as a setting to add before the update. A new key ends every open link. Existing reminders then go without a link or fall back to email. The deployment docs say both.
- **Verification** checks the MAC in constant time before any database read. One `SystemTx` lookup by link ID then returns only the organization and unit, and everything after that runs in a `TenantTx`.
- **`SchedulingContext`** (organization, unit, link, `link_version`) has a `pub(crate)` constructor that only this verification calls. Only the functions of `ats_core::scheduling::booking` accept it, and each filters on all three IDs. It is not an `AuthContext` and cannot become one.

### A6. Queued work

- **Queues:** `scheduling.invitation`, `scheduling.calendar_sync`, `scheduling.confirmation` and `scheduling.sweep` (S3), and `scheduling.reminder` (S4). Payloads hold IDs only. Each queue joins every list that an existing queue is in, the protected layout and the connection count included.
- **Enqueue** happens in the transaction that writes the row, with `enqueue_using`, and with `enqueue_after_using` for a reminder. A task that was lost is found by the sweep, every 15 minutes, one organization at a time.
- **The last check is just before the send.** After the claim and immediately before each call to a provider, the job reads again, in a short transaction, what the message rests on: the state of the event, erasure, the interviewer's access, the link version, the number and its suppression, and that the start is still ahead. It does not send when one has changed. What remains is the time of one provider call: a change that commits during it cannot recall the message. The result write is fenced, so the row then shows the change.
- **Idempotency keys:** `scheduling-invitation.<link_id>.<link_version>`, `scheduling-confirmation.<event_id>` and `scheduling-reminder.<reminder_id>`.
- **One queue for the four messages.** `scheduling.confirmation` sends the confirmation, `rescheduled`, `cancelled` and `cancelled_by_team`; its payload names the message. The claim columns of the event serve only the confirmation.
- **The change messages have no columns.** The job makes at most 5 attempts with the idempotency key `scheduling-change.<event_id>`, because an event is cancelled only once. Just before the send it reads again that the event is cancelled for that reason, and that the candidate is not erased and has an email. A lost task is not swept.
- **A confirmation that was not sent when its event was cancelled** ends `skipped`.
- **The calendar notices** (failed sync, manual cleanup, unverified event) are three more messages of `scheduling.confirmation`, enqueued in the transaction that writes the result they report. Like a change message, a notice has no columns and at most 5 attempts. Its idempotency key is `scheduling-notice.<event_id>.<sync_generation>`. Just before the send it reads again that the event is still in the state it reports, so none is sent once a reconnect has queued the event again.
- **A start that has passed.** A create with no provider event ends `failed` with `provider_error`, without a call, and a reconnect does not queue it again. Deletes and purges are always queued again. A confirmation ends `skipped`.
- **What a sync remembers between attempts** is kept in `sync_claim_token` of a row that is not claimed: that the first lookup of an ambiguous create found nothing, or that the conflict check found the interviewer busy. Every new generation clears it.
- **The audit row of a booking** holds the reminder channel and the name of the consent text. It holds no digit, digest or offer of the number.

## What each slice takes

| Slice | From this ADR |
| :-- | :-- |
| S1 | A1 (trait, hosts, authorization, ID token, revocation), A2, and the interviewer lock of A4 |
| S2 | A1 (free/busy, events, purge), A3 |
| S3 | A4, A5, A6 except reminders |
| S4 | A6 (reminders by email) |
| S7 | A6 (reminders by WhatsApp and SMS), the reminder domains of A5 |

S1 to S3 may land in several pull requests. The solver of S2 needs only A3 and starts from `main`. The booking page contract (spec §7.5) is published first as `x-contract-only` operations, so the pages are built in parallel.

## Considered options

- **A calendar SDK or a scheduling service.** Rejected: the adapters need eight calls per provider, and a service would receive candidate data.
- **`openidconnect` in Community.** Rejected: today only the Enterprise crate has it. Two fixed issuers with one algorithm need one verification function.
- **`SERIALIZABLE` instead of advisory locks.** Rejected: under load it answers with retries, and the daily cap would depend on them. The constraints stay as the backstop either way.
- **Storing the booking token.** Rejected: a copy of the database would then hold working links.

## Consequences

- Each deployment registers its own OAuth client with Google and Microsoft. Google treats calendar scopes as sensitive, so a public client may need Google's verification. Until a deployment has a client, its users cannot connect a calendar, and nobody can be scheduled.
- An erased candidate of a Microsoft interviewer gets one last cancellation message.
- Two bookings of one person in two organizations can still overlap (spec §7.6). The sync reports it as `conflict`.
