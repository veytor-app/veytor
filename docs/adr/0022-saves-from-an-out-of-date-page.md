---
status: proposed
---

# Saves from an out-of-date page, and saves whose answer is lost

Two people can have the same form open. When one of them saves, the other's page is out of date. A form that sends every field then writes the old values back over the first person's change, and nobody is told. The organization and job locks of ADR 0005 and ADR 0007 put the two writes in order; they do not notice that the second one is based on an old state.

A second problem looks similar to the person: the server stores a save, but the answer never arrives, and the page says that the save failed.

Several forms had one of the two problems. This ADR sets one rule for each, so that a new form does not have to decide again. It adds no table and no lock.

## Decision

### 1. A `PATCH` form sends only what the person changed

The page compares its values with the record the edit started from, and sends the members that differ. A member that is left out keeps its stored value, so a colleague's change to another field survives without any version.

- The comparison is with the record the edit started from, never with one that a background read brought in later.
- Members that the server validates together are sent together, for example the four salary members of a job.
- With no difference, nothing is sent.

### 2. A write that replaces a whole object carries the version the person saw

This applies to a `PUT` of settings, a configuration, or a set, when a silent overwrite loses a colleague's change.

- **Read:** the object's response has a version. It is a stored counter when the row already has one, and otherwise an opaque digest that is computed on read, which needs no migration and no work in any other writer. A digest covers every stored value that the write replaces. For a value that the response never shows, such as a key, it covers something that changes with the value.
- **Write:** the request takes an optional expected version. When it is left out, the write behaves as before, so existing API clients keep working. When the object may not exist yet, `null` means that the caller saw none.
- **Compare:** under the lock that orders the writes of that object, on the stored row, after authentication and authorization. It comes before any rule that depends on the stored state, so an out-of-date page does not get a misleading validation error.
- **Refuse:** `409` with a problem type of its own that ends in `-changed`. Nothing is written, no job is enqueued, and the answer does not describe the other change.
- **Resend:** a stale request whose values all equal the stored ones answers `200` and starts no work, so a resend after a lost answer is safe. A route gives this up when a later request of the same page would rely on the fresh version it returns, or when the request carries a value that cannot be compared, such as a key.

### 3. What the page does with a `409`

- It sends the version the edit started from. A background read must not replace that version unnoticed while an edit is open.
- It keeps what the person changed, shows the stored value in every other field, and says that the object was changed meanwhile. For the access of a user it shows the stored access only.
- It sends nothing again by itself. The next save carries the version the person was just shown.

### 4. A lost answer is neither a success nor a failure

When the outcome of a write is unknown (no answer, an unreadable answer, or a server error that can follow a commit), the page says that the change could not be confirmed. It then reads the state again and shows it. It never says that the change failed or that nothing changed.

- When a retry could create a second object, the page asks the person to check first.
- When the first attempt used up a link or a code, a refused retry still says that the first attempt may have worked.
- A refusal, and a write that was never sent because the browser was offline, keep their own messages.

## Accepted limit

When two people change the same field through a `PATCH` form, the last save wins. A list that one member carries, such as the criteria of a job, counts as one field. The same holds for the replaced sets that have no version yet: the openings and screening questions of a job, the scorecard template and the panel of a stage, and the daily ceilings of the privacy settings. Such a route gets a version by section 2 when it is next changed.

## Verification

- For each route of section 2: a stale save is refused and writes nothing; an equal resend succeeds, or is refused where section 2 says so; two saves with the same version at the same moment, ordered by a barrier, give one `200` and one `409`; a request without a version behaves as before; `401` and `403` come before `409`.
- For each form: a browser test with two sessions on the real API, where the second page is out of date, ends with both changes stored or with the notice of section 3.
- For each form: a browser test in which the server stores the write and the answer is dropped shows the message of section 4.
- No test uses a sleep.

## Considered options

- **`ETag` and `If-Match`.** Rejected: the API has no conditional requests today, a `412` would need its own handling in the client, and a proxy may change or drop an entity tag. A member of the body shows up in the API types.
- **A required version.** Rejected: it breaks existing API clients.
- **`updated_at` as the version.** Rejected: not every object has one, two writes can carry the same clock reading, and some writers do not move it.
- **Merging both edits on the server.** Rejected: weights, criteria, and access are only right as a whole, and a merge can store a state that nobody chose.
- **Locking a form while someone edits it.** Rejected: it needs leases and a way to break them, and a closed laptop would block a colleague.
