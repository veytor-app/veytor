# Inbound email

Veytor can take resumes sent to a jobs address. Your mail server or mail provider receives the
message and posts it, unchanged, to the API. Veytor runs no mail server and calls no provider.

Every attached resume waits for a person's review. A message never creates an application: a
reviewer's acceptance does.

**Somebody must look at the Candidates page regularly.** Veytor sends no message about a resume
that waits for review. Staff find waiting resumes there, in the business unit that received the
message: a notice says how many candidates have one and can show only them, and each of their rows
says **Resume waiting for review**. Open the candidate and accept or reject the file under
**Documents**.

## 1. Settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `INBOUND_EMAIL_AUTHSERV_ID` | unset | The `authserv-id` your relay writes in its `Authentication-Results` header, for example `mx.example.com`. Unset: every message posted with a relay key is refused. |
| `INBOUND_EMAIL_NEW_CANDIDATES_PER_HOUR` | `100` | Candidates one business unit may get from inbound email in a rolling hour. A message past it gets `429` with `Retry-After`. |

## 2. Create the relay key

Only a signed-in Owner or Admin can create an API key. No API key can, so sign in first and
send the session cookie. `ORIGIN` is your `PUBLIC_ORIGIN`, and both requests must carry it in the
`Origin` header.

```sh
read -r -s -p "Password: " PASSWORD
curl --fail-with-body -X POST "$ORIGIN/v1/auth/sessions" \
  -c session.cookies \
  -H "Origin: $ORIGIN" \
  -H "Content-Type: application/json" \
  --data-binary @- <<JSON
{"organization_slug": "$ORGANIZATION_SLUG", "email": "$ADMIN_EMAIL", "password": "$PASSWORD"}
JSON
```

Create an API key with `inbound_email_relay` set to `true` and a grant for one business unit.
The response shows the key once: store it where your relay reads it.

```sh
curl --fail-with-body -X POST "$ORIGIN/v1/api-keys" \
  -b session.cookies \
  -H "Origin: $ORIGIN" \
  -H "Content-Type: application/json" \
  -d '{"name": "Jobs mail relay", "inbound_email_relay": true,
       "grant": {"role": "recruiter", "business_unit_id": "'"$UNIT_ID"'"}}'
```

Then sign out and remove the cookie file:

```sh
curl -X DELETE "$ORIGIN/v1/auth/sessions/current" -b session.cookies -H "Origin: $ORIGIN"
rm session.cookies
```

If your password contains `"` or `\`, escape it as JSON requires.

The relay key can do one thing: post a message to its own unit. Every other operation answers
`403`, whatever role the grant names.

A unit has at most one relay key that is not revoked. An expired key still counts: revoke it
before you create the next one, or the request gets `409`.

## 3. Post each message

Send the raw message, at most 25 MiB, to the unit's address. Add `?job_id=` when the mailbox
belongs to one job. To try the address by hand:

```sh
curl --fail-with-body -X POST "$ORIGIN/v1/business-units/$UNIT_ID/inbound-email?job_id=$JOB_ID" \
  -H "Authorization: Bearer $RELAY_KEY" \
  -H "Content-Type: message/rfc822" \
  --data-binary @message.eml
```

Do not pipe mail into this command. It exits `22` for every refusal, and a mail server such as
Postfix reads exit codes as `sysexits.h`: `22` is a permanent failure, so a temporary `429` or
`503` would bounce. Without `--fail-with-body` it exits `0` and the message is lost.

### The pipe script

Pipe each message into a script that returns one of two exit codes:

- `0`: Veytor took the message, or the mailbox a person reads took it. The mail server drops it.
- `75` (`EX_TEMPFAIL`): the mail server keeps the message and tries again.

```sh
#!/bin/sh
# Reads one message on standard input and posts it to Veytor.
# Exit 0: the message is taken. Exit 75: the mail server must keep it and retry.
umask 077
msg= answer=
trap 'code=$?; rm -f "$msg" "$answer"; [ "$code" -eq 0 ] || code=75; exit "$code"' EXIT
trap 'exit 75' HUP INT TERM
set -u

# Sets ORIGIN, UNIT_ID, RELAY_KEY, REVIEW_ADDRESS, and optionally JOB_ID and SENDMAIL.
. "${INBOUND_EMAIL_CONF:-/etc/veytor/inbound-email.conf}"

msg=$(mktemp) && answer=$(mktemp) || exit 75
cat >"$msg" || exit 75

url="$ORIGIN/v1/business-units/$UNIT_ID/inbound-email"
[ -z "${JOB_ID:-}" ] || url="$url?job_id=$JOB_ID"

# The key goes through standard input, so the process list does not show it.
status=$(printf 'header = "Authorization: Bearer %s"\n' "$RELAY_KEY" |
  curl --config - --fail-with-body --silent --show-error \
    --connect-timeout 30 --max-time 300 \
    --output "$answer" --write-out '%{http_code}' \
    -X POST "$url" \
    -H "Content-Type: message/rfc822" \
    --data-binary @"$msg")
result=$?
# A success counts only when the whole answer arrived.
case "$result:$status" in
  0:2??) ;;
  *:2??) status=000 ;;
esac

# Hands a refused message to the mailbox a person reads.
keep() {
  "${SENDMAIL:-/usr/sbin/sendmail}" -i "$REVIEW_ADDRESS" <"$msg" || exit 75
  exit 0
}

case "$status" in
  200 | 201)
    # Another server answering at a wrong address must not take the message.
    grep -q '"candidate_id"' "$answer" || exit 75
    exit 0
    ;;
  401 | 403 | 429) exit 75 ;;
  409)
    grep -Eq 'urn:talvoro:problem:(job-state-conflict|pipeline-not-ready)"' "$answer" && exit 75
    keep
    ;;
  4??) keep ;;
  *) exit 75 ;;
esac
```

The script needs `curl` 7.76 or later. Its configuration file holds the relay key: make it
readable only by the user that runs the script.

```sh
ORIGIN='https://ats.example.com'
UNIT_ID='<business unit id>'
JOB_ID=''
RELAY_KEY='<relay key>'
REVIEW_ADDRESS='jobs-review@example.com'
```

`REVIEW_ADDRESS` must deliver to a mailbox that a person reads, and never back into this script.

With Postfix, run the script from a `pipe(8)` transport. Do not set the `D`, `F`, `O`, or `R`
flags: each adds a header above your `Authentication-Results` header (section 4), and Veytor then
refuses every message.

The mail server's queue lifetime limits the retries (`maximal_queue_lifetime` in Postfix, five
days by default). After that the message is returned to its sender and never reaches the review
mailbox. Watch the queue, and fix a refused key or a job that is not open before then.

With a provider such as Mailgun, SendGrid, or Postmark, configure it to deliver the raw MIME
message to a small service of yours. That service posts it the same way and treats each answer as
the script does: it keeps the message until Veytor or the review mailbox has taken it.

## 4. Authenticate the sender

The `From` header proves nothing by itself, so your relay must check it:

1. Run DMARC on the received message.
2. Remove every `Authentication-Results` header that carries your `authserv-id` and arrived
   with the message.
3. Add your own `Authentication-Results` header (RFC 8601) as the **first header field**.

Veytor accepts a message from the relay key only when that first header reports `dmarc=pass` and
its `header.from` domain is the domain of the `From` address. Anything else gets `422` with the
code `inbound_email.sender_unverified`, and nothing is stored.

A person can also import a message by hand with a session or an ordinary API key that has
`candidates.manage`. Veytor then reads no `Authentication-Results` header and shows who posted
the message.

## 5. Keep what Veytor refuses

Keep refused messages in a mailbox that a person reads. The script in section 3 treats the
answers this way:

| Answer | What the relay does |
| --- | --- |
| `201`, `200` | Done. `200` means that this message was already received. |
| `429`, `503`, `500`, and every other `5xx` | Keep the message and retry. |
| No answer: network, DNS, TLS, or timeout error | Keep the message and retry. |
| `401`, `403` | Keep the message and retry. The key is wrong, expired, or revoked: fix it. |
| `409 job-state-conflict`, `409 pipeline-not-ready` | Keep the message and retry after the job is open and has a stage. |
| Any other `409` (such as a different message under the same `Message-ID`), `400`, `404`, `413`, `415`, `422`, and every other `4xx` | Do not retry. Put the message in the mailbox a person reads. If that fails, keep the message and retry. |
| Anything else, such as a redirect, or a `200` without a result | Keep the message and retry. Check `ORIGIN`. |

A message needs one `From` address, a `Message-ID`, and at least one PDF, DOCX, JPEG, or PNG
attachment. It may have at most five: a message with a sixth is refused whole (`422`, code
`inbound_email.too_many_attachments`), and none of it is stored. The text of the message is never
stored.

## 6. Before you roll back

The only way back to an earlier version is to restore the backup that you took before the update,
with the old build. Never start the old build on the updated database. See
[Back to an earlier version](backup.md#back-to-an-earlier-version).

Before you restore:

1. **If the earlier version has no inbound email, point the jobs address at the review mailbox**, so
   that no new message goes to the pipe script. With a mail provider, change the provider's route to
   that mailbox. Messages that already wait in the queue for a retry need the new route too: in
   Postfix, `postsuper -r ALL deferred`, run as root, queues them again and leaves the messages that
   you put on hold where they are.
2. **Download the resumes that arrived by email after the backup**, whatever the earlier version is.
   The restored installation does not have them, and the mail server does not send them again. Then
   stop the server at once. While it is stopped, the pipe script gets no answer or a `5xx`, and the
   mail server keeps each new message for a retry (section 5).

After you restore, check the relay key of each unit:

- **The earlier version has no inbound email:** there is nothing to do. The restored database does
  not contain the relay keys.
- **The earlier version has inbound email, and you created the key after the backup:** the restored
  database does not contain that key, so the script gets `401` and the mail server keeps the
  messages. Create a new key (section 2) and put it into the script's configuration before the queue
  lifetime ends, or the messages return to their senders. If the request gets `409`, the unit's
  older key is active again: revoke that one first.
