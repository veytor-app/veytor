# Signed webhooks

Veytor sends a signed HTTP `POST` to your endpoint when a person must decide something. Owners and
admins manage endpoints through `/v1/webhook-endpoints`. An organization has at most 10.

## Events

| Type | Sent when | `data` |
| :--- | :--- | :--- |
| `job.approval_requested` | A job is submitted for approval, every time | `job_id`, `approval_id`, `submitted_by_user_id` (`null` when an API key submitted it) |
| `webhook.test` | Someone asks for a test event | `endpoint_id` |

An endpoint may also subscribe to `shortlist.ready_for_review` and `offer.approval_requested`.
They are not sent yet.

Payloads carry IDs only, never a name, an email, a title, or other text:

```json
{
  "id": "0b6f2c1e-6a1c-4f0a-9d5a-0f3f4a6f2b11",
  "type": "job.approval_requested",
  "created_at": "2026-12-05T12:00:00Z",
  "organization_id": "7d9a4a3e-0c1b-4a55-9b5e-6a2f7d9c1e20",
  "business_unit_id": "3f1e8b7a-52c4-4d8e-a0c9-1b6d2e4f8a33",
  "data": {
    "job_id": "c2a7d9e4-1f3b-4c6a-8e0d-5b9f7a1c2d44",
    "approval_id": "9e4b1a6c-7d2f-4e8b-b3a5-0c8d6f2e1a55",
    "submitted_by_user_id": "5a3c8e1f-9b4d-4a7c-92e6-d1f0b7c3a966"
  }
}
```

`business_unit_id` is `null` on `webhook.test`.

## Headers

| Header | Value |
| :--- | :--- |
| `Content-Type` | `application/json` |
| `User-Agent` | `Veytor-Webhooks/1` |
| `X-Veytor-Event` | The event type |
| `X-Veytor-Delivery` | The delivery ID, the same for every attempt of one delivery |
| `X-Veytor-Signature` | `t=<unix seconds>,v1=<hex>` |

## Verify the signature

`v1` is the lowercase hex HMAC-SHA256 of `<t>.<raw body>`, keyed with the whole signing secret
(`whsec_…`). The secret is shown once, when the endpoint is created or the secret is rotated.

1. Compute the HMAC over the exact bytes you received, before parsing them.
2. Compare it with `v1` in constant time.
3. Reject a `t` more than 5 minutes from your clock. Each attempt has a new `t`.
4. Ignore a payload whose `id` you already processed.

```python
import hashlib
import hmac
import time


def verify(secret: str, header: str, body: bytes) -> bool:
    parts = dict(item.split("=", 1) for item in header.split(","))
    signed = parts["t"].encode() + b"." + body
    expected = hmac.new(secret.encode(), signed, hashlib.sha256).hexdigest()
    fresh = abs(time.time() - int(parts["t"])) <= 300
    return fresh and hmac.compare_digest(expected, parts["v1"])
```

## Delivery and retries

Answer any `2xx` within 10 seconds. Veytor retries a network or TLS error, a timeout, a `5xx`,
`408`, and `429`. Any other status, a redirect, and a blocked address fail the delivery at once.

A delivery has at most 8 attempts. The waits are 1, 4, 16, 64, and 256 minutes, then 6 hours
twice, each with up to 20% added at random. A `Retry-After` on a `429` lengthens the wait, up to
6 hours. A lost attempt counts as one of the 8.

A receiver can get the same delivery again, for example when the server stops before it stores your
answer. Ignore an `X-Veytor-Delivery` ID that you have already handled.

Events are not ordered. Disabling or deleting an endpoint cancels its pending deliveries;
enabling it again does not resume them. The delivery log and the events are kept for 30 days, and
you can redeliver any delivery that is no longer pending.

## Which URLs are accepted

The URL must be `https`, without user information, and at most 2,048 characters. Veytor refuses
loopback, private, link-local, and other non-public addresses, checked when you save an address
literal and again on every attempt. Redirects are not followed and no proxy is used. Operators
can change these rules: see [configuration](../deployment/configuration.md#webhooks).
