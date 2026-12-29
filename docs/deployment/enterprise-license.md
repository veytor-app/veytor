# Enterprise license

Only the Enterprise build (`veytor-ee`) reads a license. The Community build
(`ats-api`) ignores it and logs once that
license keys apply to the Enterprise build only.

**Version 1.1.0 rejects every license key**, because it carries no vendor key to check them with.
An Enterprise build then runs with the Community features. See the
[known limits](../releases/v1.1.md#enterprise-licenses). A later version will accept licenses; the
rest of this page describes that version.

## Setting the key

| Environment variable | Value |
| --- | --- |
| `VEYTOR_LICENSE_KEY` | One or more license keys, separated by commas. Unset or empty: no organization has a license. |

Set it in the server's environment and restart the server. Keys are read once,
at startup. The server logs one event for each key: `license.loaded`, or
`license.rejected` with the key's position and a reason (`malformed`,
`bad_signature` or `invalid_payload`). A rejected key has no effect, and it
never stops the server from starting. At most 64 keys of at most 8 KiB each are
read.

**Settings > License** shows each organization what its license allows and which
keys were rejected.

## Several organizations

A license names one organization and applies to that organization only. An
install that hosts several licensed organizations lists one key for each,
separated by commas. The other organizations run as the Community Edition. To
create the first organization with the ID a license was issued for, use
`bootstrap --org-id <uuid>`.

## Renewal

Add the new key next to the old one and restart the server. When several keys
name one organization, the one that expires last applies. A new key applies as
soon as it is read, even when its term starts later. Remove the old key at any
later restart.

## What happens at expiry

The license stops applying at its expiry time, while the server runs, with no
restart. The organization then behaves as on the Community Edition:

- no session ends, and password sign-in, password reset and invitations keep
  working;
- single sign-on and compliance export packs are refused;
- client reviewers have no role and no access. Their memberships are kept and
  cannot be newly granted. An invitation that grants one cannot be accepted
  until a valid license applies;
- no data is deleted or hidden from the organization's own staff.

Everything works again once a valid license is configured. A warning appears in
**Settings > License** during the last 30 days of the term.

## Offline guarantee

The server checks a key against a public key that it carries. It makes no network
call, sends no telemetry and needs no activation server.

## What the license check does and does not stop

| Case | Result |
| --- | --- |
| A key that the vendor did not sign, or a key with an edited payload | Rejected. |
| A key of another organization | It applies only to the organization it names. |
| The same key on another install | **Not stopped.** It works on any install that has an organization with the same ID. The license term and the contract are the control. |
| A server clock set back | Not stopped. Offline verification has no trusted time. |
| A rebuilt server that trusts another signing key | Not stopped. The license of the Enterprise source forbids it. |

A license key is not a secret, but logs and API responses never contain it.
