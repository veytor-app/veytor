# Imported candidate privacy notices

An import that creates a candidate schedules the notice seven days before the earlier of
30 days and one calendar month after creation. A pending stage email brings the task forward.
The worker checks the current address before sending. An hourly sweep restores missing tasks.
An accepted email can be reopened by a permanent bounce or a correction of the covered address.

## Configuration

Set the following on every API and worker instance. An empty setting has the same effect as
an absent one. Enable the inbound relay before enabling email delivery.

| Setting | Value | Requirement |
| --- | --- | --- |
| `OUTREACH_LINK_KEY` | Standard base64 of at least 32 random bytes | Required for notice email, together with the ID |
| `OUTREACH_LINK_KEY_ID` | Unique, nonempty ID without whitespace, commas or colons | Required with the key |
| `OUTREACH_LINK_KEYS_PREVIOUS` | Up to three comma-separated `id:base64` pairs with distinct IDs | Required during planned rotation |
| `OUTREACH_INBOUND_SECRET` | At least 32 bytes of secret text shared with the relay | Required for notice email |
| `OUTREACH_REPLY_DOMAIN` | Domain of the outgoing Message-ID | Optional, defaults to the domain of `EMAIL_FROM` |
| `SCREENING_HASH_KEY` | Standard base64 of exactly 32 bytes | Required for the keyed recipient digest |

Use the same screening hash key across the installation. The existing email transport and
`PUBLIC_ORIGIN` must be configured for the notice link. Without a link key or inbound secret,
the worker uses the phone notice path. If no channel is available, staff can record delivery.
The signed Message-ID lets the relay associate a bounce with one send. Keep the secret, raw
body, signature and Message-ID out of access logs.

## Inbound relay

Send one JSON object per `POST /v1/webhooks/email/inbound/generic_json` with
`Content-Type: application/json`. Sign the exact body bytes with HMAC-SHA256 using the
UTF-8 bytes of `OUTREACH_INBOUND_SECRET`. Set `X-Veytor-Signature` to `sha256=` followed
by the 64 hexadecimal digits of the digest. The body limit is 1 MiB. No session, cookie,
API key or Origin header is needed.

A permanent bounce must come from the provider's delivery status channel. Copy the original
Message-ID and recipient from that event.

```json
{
  "type": "bounce",
  "original_message_id": "<n.00000000-0000-4000-8000-000000000001.example@example.org>",
  "recipient": "candidate@example.org",
  "permanent": true
}
```

The example uses a placeholder MAC. A real MAC is the unpadded base64url encoding of the
32-byte digest. The relay sends ordinary mail as `type: "message"` with `recipients`,
`from`, `subject`, `text`, `message_id` and optional `in_reply_to`, `auto_submitted`
and `precedence`. The notice backstop ignores messages and temporary delivery failures.
An authenticated delivery returns an empty 200, including an unmatched bounce. A missing
or invalid signature returns 401. An oversized body returns 413. Retry a 503.

## Rotation and emergency revocation

Deploy a new key and ID together, moving the old pair into the retained set. Keep a previous
key for at least 150 days after rotation and until the last outstanding message under it has
expired. A retained key continues to authenticate bounces.

For emergency revocation, rotate first and keep the old key configured while running
`ats-api revoke-outreach-key <previous-key-id>` with the serving database configuration.
The command refuses the current ID. It commits once per organization, clears affected notice
markers and invalidates outstanding sends. If it fails, repeat it before removing the key.
Remove the revoked key from the retained set on all instances after successful completion.
