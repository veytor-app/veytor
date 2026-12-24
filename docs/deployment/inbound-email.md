# Inbound email

Veytor can take resumes sent to a jobs address. Your mail server or mail provider receives the
message and posts it, unchanged, to the API. Veytor runs no mail server and calls no provider.

Every attached resume waits for a person's review. A message never creates an application: a
reviewer's acceptance does.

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
belongs to one job.

```sh
curl -X POST "$ORIGIN/v1/business-units/$UNIT_ID/inbound-email?job_id=$JOB_ID" \
  -H "Authorization: Bearer $RELAY_KEY" \
  -H "Content-Type: message/rfc822" \
  --data-binary @message.eml
```

From a mail server, pipe the message to the same command and use `--data-binary @-`. With a
provider such as Mailgun, SendGrid, or Postmark, configure it to deliver the raw MIME message to
a small service of yours that posts it this way.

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

Keep refused messages in a mailbox that a person reads. Treat the answers this way:

| Answer | What the relay does |
| --- | --- |
| `201`, `200` | Done. `200` means that this message was already received. |
| `429`, `503` | Retry later. |
| `409 job-state-conflict`, `409 pipeline-not-ready` | Keep the message and retry after the job is open and has a stage. |
| `409` for a different message under the same `Message-ID`, `413`, `422`, `404` | Do not retry. Put the message in the mailbox a person reads. |

A message needs one `From` address, a `Message-ID`, and at least one PDF, DOCX, JPEG, or PNG
attachment. At most five attachments are kept. The text of the message is never stored.
