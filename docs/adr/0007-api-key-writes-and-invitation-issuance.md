---
status: proposed
---

# API key writes and invitation issuance: which locks they take, and how an email send fits around them

The spec `docs/specs/multi-tenant-workspaces.md` (S8a items 13 and 14, §6.2, §7.5, §7.7) asks for two things that need a database design:

1. A key is only stored or revoked while its caller is still allowed to do that.
2. An invitation email is never sent while the organization lock is held, and a failed send leaves everything as it was.

A first attempt failed review three times: a check made before the transaction, an email sent under the lock, and a password reset that took the organization lock and stalled behind that email. This ADR fixes the rules once, and it decides only these two things. It adds no table. Its one schema change is a plain index (§2). It changes no contract of ADR 0003.

## Supported deployment

The rules below hold for this deployment, and the ADR adds no mechanism that detects a different one:

- One PostgreSQL primary per Veytor deployment, and one database on it. No writable clone of the primary exists; keeping it that way is the deployer's duty.
- The API connects to PostgreSQL directly. There is no session-affine or transaction-pooling proxy between them.
- The API processes are stopped, and have exited, before processes of a new release accept invitation writes (a stop-then-start, as the staging stack already deploys). The team routes on `main` resend without the organization lock and without the version check of §2, so an old and a new binary must never serve invitation writes together.

## Decision

### 1. Key issuance and revocation lock the caller, in a fixed order

`POST /v1/api-keys` and `DELETE /v1/api-keys/{id}` run in one `TenantTx` and take these locks, in this order, before they read anything they decide on:

1. The organization row, **`FOR NO KEY UPDATE`**. This is the lock the team writes of §7.5 take. It orders the key write against a change to a business unit the key names and against every other team write. It is not `FOR UPDATE`, because every insert into a table with a foreign key to `organizations` (a reset token, a session at sign-in, an invitation) takes `FOR KEY SHARE` on that row, and `FOR UPDATE` conflicts with it: a reset email would wait for a key or team write. S8a1 changes the lock statement (`LOCK` in `repo/organizations.rs`) for every writer that takes it.
2. For a revocation, the target `api_keys` row, `FOR UPDATE`. It is taken before the caller's own rows, so no row of the caller's account is held while the request waits for it.
3. The caller's `users` row, `FOR SHARE`.
4. The caller's `sessions` row, `FOR SHARE`.

The transaction then reads the injectable clock after the last lock is held. It re-reads the caller's status and organization role, the session row (a session that is gone is `401`), the session's idle and absolute expiry on that clock reading, and, for creation, the business unit of the grant. It decides on those rows, writes the key or the revocation and the event, and commits. It never decides on the `AuthContext` of the request, whose permissions were read when the request arrived. The clock reading is the decision time: a credential that expires in the milliseconds after it is treated as valid, as a request served a moment earlier would have been.

Why the caller's two rows are enough. Every write that can end the caller's session or take away `api_keys.manage` updates the caller's `users` row or the caller's `sessions` row: a password reset confirmation, `POST /v1/me/password`, deactivation, demotion, sign-out. `FOR SHARE` conflicts with the `FOR NO KEY UPDATE` that an `UPDATE` takes on those rows. So each competing write either commits first (the key request then reads the new state and answers `401` or `403`) or waits for the key request to commit.

Rules that keep this deadlock-free and cheap:

- **A request that lacks the permission never waits for a lock.** Before the transaction, the handler checks the permission from the request's `AuthContext` and answers `403` without a locking transaction. That check is only a filter: the check under the locks decides.
- **Guarded transactions run at `READ COMMITTED`, set explicitly** as the first statement of the transaction (the database default, stated so that a role default of `REPEATABLE READ` cannot give a snapshot taken before the lock). S8a1 adds a `TenantTx` constructor for guarded writes that does this.
- **Lock waits are bounded.** The transaction sets `SET LOCAL lock_timeout` (default two seconds, configurable) before its first lock. On a timeout it rolls back, nothing is written, and the request answers a retryable `503` with `Retry-After`. `main` has no mapping for this: PostgreSQL reports SQLSTATE `55P03`, which would fall through to `DbError::Query` and a `500`. S8a1 adds `DbError::LockTimeout`, converted from `55P03` only, and lets a `ServiceUnavailable` carry a `Retry-After` (the `lock_timeout` rounded up to whole seconds, at least one).
- **One order everywhere:** organization row, `api_keys` rows, `users` rows, `sessions` rows. A team write already takes the organization row before the target's `users` row, and nothing else takes an `api_keys` row while holding another lock.
- **The usage timestamp of a key is its own transaction.** `last_used_at` is written in a short transaction that never holds or waits for the organization lock, and only after the key was accepted as the principal (spec §7.1 step 4). The invitation operations of §2 write it only after their last credential check passed, so a request that answers `401` at that check writes nothing.
- **The session's activity write is deferred the same way.** The key and invitation operations resolve the session without extending it, and write the extension after the final credential check, in a short transaction of its own with no organization lock. The write is guarded: it locks the session row, reads the clock after that lock, writes nothing when the session is missing or expired on that reading, and moves `last_seen_at` and the idle expiry only forward and only when due. A late `401` leaves them as they were. S8a2 moves this deferral into the extractor for every route.
- **Password reset issuance and confirmation take no organization lock.** They touch `password_reset_tokens`, the user's `users` row and the user's `sessions` rows, in an order that agrees with the one above. A stuck team write never holds up a recovery.
- **The check is a re-read, not a version column.** A caller's authorization is a handful of rows.
- **The caller's session is the one that authenticated the request.** A key created earlier keeps working after its creator's session ends (spec §5.5).

A `DELETE` of a key that is already revoked changes nothing and logs nothing. Two concurrent revocations of one key log one `api_key.revoked`: the second sees the row already revoked after it takes the organization lock.

### 2. An invitation email is sent between two transactions, with nothing stored before the send

Creation, replacement, and resend of an invitation run in these steps. Revocation has no send, so its guard and write are one guarded transaction (below).

1. **Guard (short guarded transaction).** Take the organization lock, bounded by the `lock_timeout` of §1. First re-validate the caller's credential on the stored rows, as step 3 does, and derive the caller's permissions from them, not from the request's `AuthContext`. Then run every guard of the operation: permission, the target and the pending invitation under P16 (spec §6.2), validation, conflicts. Record the **observed state**: the newest invitation row of the organization for the address, in any status, by `created_at` (or none), with its ID; and, when one is pending, its ID and token hash. Choose the `created_at` of a new row now, strictly later than every row of that address. The work under the lock does not grow with the request: before the transaction the handler caps the number of membership entries (at the number of business units the caller can read, and never above the cap in the OpenAPI document) and rejects duplicates with `422`, and under the lock the list is resolved with one tenant-scoped query. The membership rows of an invitation and of its acceptance are written with one multi-row statement each, not one per entry. S8a3 adds the plain index `invitations_address_history_idx` on `(organization_id, email, created_at DESC)` in a migration of its own, so the newest-row read is an index scan with a limit of one row. Then commit. Nothing is stored for a creation, and nothing changes for a replacement or a resend.
2. **Send (no transaction, no lock).** Send the email through `EmailSender` under one end-to-end deadline (`VEYTOR_EMAIL_SEND_DEADLINE_SECS`) that wraps the whole call, retries included; the SMTP adapter on `main` applies its timeout to the transport only. A failure ends the request: `502 upstream-failed` (`503` when email is not configured). Nothing was written, so the invitations are as they were, and the link of the failed email was never stored, so it never works. The delivery key is `invitation.<invitation id>.<sent_at in microseconds>.<issuance_id>` (spec §7.5). `sent_at` is at least one microsecond later than the stored one, and `issuance_id` is a random UUID chosen for each issuance and never stored, so two issuances never share a key, also with a held clock.
3. **Write (second guarded transaction).** Take the organization lock again, then re-validate the caller's credential on the stored rows under locks, in the order of §1: for a session, the caller's `users` and `sessions` rows; for a key, the key's `api_keys` row. Derive the permissions from those rows. The permissions that `AuthContext` captured are never reused, before or after the send: a session that ended, a demotion, a deactivation, or a revoked key during the send makes the write refuse with `401` or `403`. **The caller's permissions come first**: every check that depends only on the caller and the request runs before the comparison, so a caller who lost a permission never gets a `409` that shows another administrator's change. Then compare the observed state with the stored one: the newest row for the address must be the observed one (or still none), whatever its status now, and a pending invitation must have the same ID and token hash. Any other difference answers `409 conflict` and writes nothing. Only then rerun the guards of step 1 on what is stored now, and write: insert the new invitation, or revoke the replaced one, or update `token_hash`, `sent_at` and `expires_at`, together with the event. **The statement that writes carries the observed version**: a resend's `UPDATE` and a replacement's revoke have `WHERE id = <observed id> AND status = pending AND token_hash = <observed token hash>`, so a competing commit that landed after the read makes the statement change no row, and a statement that changes no row is never a success: the request rolls back and answers `409`. Under `READ COMMITTED` a statement that waited on a locked row re-evaluates its `WHERE` on the committed version. A replacement revokes exactly the observed row. Commit. Write the key's `last_used_at` and the session's activity after the commit (§1).

**Revocation** (`DELETE /v1/invitations/{id}`) takes the organization lock first, re-validates the caller's credential as in step 3, reads the target, and revokes it in one transaction. It stays bound to the ID in the path. A revoke that commits before a replacement or resend reaches step 3 makes that request answer `409`. After a resend of that ID it finds the same row with its new token and revokes it. After a replacement it names the old, revoked ID, finds no pending row, and answers `404`; the replacement stays pending. Following the address instead could point a member's revoke at an owner or admin invitation, which P16 forbids.

What this gives, and what it does not:

- No email is sent while the organization lock is held, so a slow provider holds up no key request, team write or reset.
- A failed send changes nothing, and the previous link keeps working, because the old row is untouched until step 3. The previous link of a replacement or a resend stops working when the commit of step 3 returns, which is before the response.
- **A guard, credential check or lock timeout that fails in step 3 after a successful send** answers with its error (`401`, `403`, `409`, `422`, or the retryable `503`) and writes nothing. The recipient holds an email whose link was never stored (`400 invalid-token`). This needs a competing write between steps 1 and 3. The requester repeats the operation, which is a new issuance with its own token and key. A privileged invitation that a user session creates for the same address during a key's send is never replaced or revoked by the key's request: the request answers `409 conflict`, the privileged invitation stays unchanged, and exactly one email was sent for the key's request (the dead link above). Spec S8a item 14 (c) states and tests this outcome, and **this ADR and the spec PR that re-slices S8a merge together**. The rule "no email for a key's rejected request" holds for a request that a guard rejects in step 1, which comes before the send.
- **Overlapping requests for one address or one invitation: at most one commits.** The first to reach step 3 wins, and every other request answers `409`. Each of those may already have sent an email whose link never works. This is not prevented before the send: the requests need two administrators acting on the same address within the send time, and the cost is one dead link per loser. A success response means that the exact token the provider accepted was current when the transaction committed; a later request that observes it supersedes it, and the commit order, not the delivery order, decides which link works.
- **An unknown outcome** (the connection is lost, the process exits, or the request is cancelled at or after the `COMMIT`): the stored state is either the old one or the new one, and the mailed link works only in the second. The requester gets no success body. `GET /v1/invitations` shows whether the new invitation is there, but only while it is pending; once it is accepted or revoked the list cannot tell a committed issuance from a rollback, so the requester treats the outcome as unknown. A retried resend may answer `404`. A retried creation answers `409 conflict` with no send when the link was accepted (a user holds the address), and issues a new invitation when the row was revoked. Repeating the operation is safe: it is a new issuance that invalidates every earlier link. A disconnected client no longer stops an issuance after its send has started: the send and the second transaction run in a task of their own. A process that exits still can.
- The password reset email already goes out from a tracked background task after the `202` (spec §7.4) and holds no lock. It keeps doing that.

### 3. Tests

The spec carries the cases (S8a items 13 and 14). The competing write holds a lock in a separate transaction, the test observes the request waiting for it (a bounded read of `pg_locks`), and no case sleeps. An implementation that checks the caller before the transaction, or sends mail under the organization lock, fails them. In addition:

- A member's request gets `403` while a competing transaction holds the organization lock, and never appears as waiting for it.
- A role default of `REPEATABLE READ` does not change the result of the create-and-revoke regression.
- A competing transaction holds the caller's `sessions` row: the key request waits, a sign-in and a reset confirmation of the same account complete within the timeout plus a small margin, and the key request answers `503` with nothing stored. `55P03` converts to `LockTimeout` and no other SQLSTATE does.
- With a key whose use is due, the key is revoked while its invitation email is held: after release the request answers `401` and `last_used_at` is unchanged. A late `401` leaves the session's `last_seen_at` as it was. Two delayed session touches released in reverse order leave the later times, and a touch released after the session expired changes nothing.
- A resend and a replacement whose competing commit lands after the read answer `409`, and the stored token is the other writer's. A create that another create overtook, committed, and revoked during its send answers `409`.
- A lost acknowledgment, then the link accepted: the pending list is empty, and the retried create answers `409` and sends nothing. The same with the row revoked: the retry issues a new invitation.
- The statements run under the lock for the largest admitted membership list, and for the acceptance of an invitation with a long list, are constant in number.
- The index migration is idempotent, and the index exists, is valid, and has the column order above.

## Considered options

- **A staged invitation row** (`pending_send`, promoted after the send). Rejected: it needs a migration, a new state in every invitation query and the expiry sweep, and a cleanup of rows that never got promoted.
- **Send first, then write, with no guard before the send.** Rejected: every request that fails a permission, conflict or validation check would still send an email.
- **Commit, then send, and compensate when the send fails.** Rejected: the old link would stop working before the new one exists, and a crash between the commit and the compensation leaves the invitee with no working link.
- **A transactional outbox for the send.** Rejected here: the response must report `502` for a failed send, and an outbox answers before the send.
- **Admission: one send at a time per recipient** (a session advisory lock on a connection of its own). Rejected: it needs a connection budget, a lock-ownership check around the send, and startup checks for the deployments in which the lock does not hold. It would only remove the dead link of an overlapping loser, a rare case that needs two administrators and costs one email.
- **A version column on the caller's `users` row.** Rejected: a migration, and a row lock gives the same result.
- **The organization lock alone for the key write.** Rejected: a password reset or a sign-out does not take it. Making them take it would put recovery behind team writes, which was the stall found in review.
- **`FOR UPDATE` on the organization row.** Rejected: it conflicts with the `FOR KEY SHARE` of every foreign-key insert.
- **`FOR UPDATE` on the caller's rows.** Rejected: two key requests of one caller would wait for each other for no reason.
- **A compatibility phase for the cutover.** Rejected: it adds a release for a case that stop-then-start already excludes, and the old resend route cannot be changed after the fact.

## Consequences

- Every key write takes up to four locks and runs a few extra single-row reads. Key writes are rare.
- A session activity update of the caller waits for a key write in flight, for milliseconds. A wait for the target key row happens before any row of the caller's account is held.
- Invitation revocation now takes the organization lock like the other team writes.
- Invitation requests make two database round trips around the send and take the organization lock twice, for milliseconds each time and never during the send.
- The delivery key of an invitation has a fourth part, `issuance_id`. Spec §7.5 and S8a item 8 name it.
- A recipient can, rarely, get an email with a link that never worked. The requester sees the error. A person who clicks it gets `400 invalid-token` and asks for a new invitation.
- A lock timeout answers a retryable `503` instead of waiting longer: a short, visible failure instead of a stalled recovery.
- The next ticket that sends email from a request with a lock held follows the same shape: guard, release, send, write again.
- A rollback to a binary older than S8a3 needs that release's code plus the migration file of the index, because the migration stays applied and an older binary does not embed it.
- S8a1 and S8a3 build to this ADR. S8a2 does not depend on it.
- **Not covered:** a sign-in in flight, which verified the password before a reset confirmation and creates its session after it, leaves a live session that the key check would accept. That race is in `auth/sign_in.rs` on `main`, not in these writes, and has its own ticket. `update_user` on `main` reads the target's old role before it takes the organization lock; S8a3 moves that read under the lock for every user write (spec S8a items 6 and 13), so the ADR needs no rule for it.
