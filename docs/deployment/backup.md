# Back up and restore

This page backs up an installation made as in [Install Veytor](install.md), and restores it into an
empty server. It works for both database layouts, one role and two roles.

**A restore goes back in time.** People who were erased after the backup are back, with their
data, and consents withdrawn after the backup are active again. Nothing in the restored
installation says so. You repeat those erasures and withdrawals yourself, from a list that you
[keep outside the database](#keep-the-list-of-erasures-and-withdrawals).

- [What belongs to one backup](#what-belongs-to-one-backup)
- [Back up](#back-up)
- [Keep the list of erasures and withdrawals](#keep-the-list-of-erasures-and-withdrawals)
- [Restore](#restore)
- [What a restore sends again](#what-a-restore-sends-again)
- [Back to an earlier version](#back-to-an-earlier-version)
- [Not tested](#not-tested)

## What belongs to one backup

| Part | Where it is | Without it |
| :--- | :--- | :--- |
| The database | PostgreSQL | Everything is lost. |
| The roles | PostgreSQL; `pg_dump` leaves them out | The database cannot be restored with its owners and grants. |
| The stored files | The S3 bucket, or `STORAGE_LOCAL_ROOT` | Every resume and other document is lost. |
| The settings | `veytor.env`, or wherever you keep them | The [identity digest key](configuration.md#identity-digest-key) and the [keys for stored secrets](configuration.md#stored-secrets) cannot be replaced. |

The settings hold the keys that open the data in the dump. Store them apart from the dump, readable
by you only. `roles.sql` holds password hashes, and the dump and the files hold personal data:
protect them too, and delete old backups: they still hold the people whom you have erased since.

## Back up

The server can keep running. Run the commands in this order on the machine of the installation:
the database first, the files after it, so that each file that the dump names is in the copy,
unless it was deleted in between.

```bash
umask 077
BACKUP="$HOME/veytor-backup/$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$BACKUP"
```

**The database and the roles** need a PostgreSQL superuser. `psql`, `pg_dump`, and `pg_dumpall` ask
for its password. Change the host and port if your database is elsewhere.

```bash
pg_dump -h localhost -U postgres -Fc -f "$BACKUP/veytor.dump" veytor
pg_dumpall -h localhost -U postgres --roles-only -f "$BACKUP/roles.sql"
```

**The files**, with `STORAGE_BACKEND=local`:

```bash
(set -a; . "$HOME/veytor/veytor.env"; set +a
 cp -a "$STORAGE_LOCAL_ROOT" "$BACKUP/files")
```

With `STORAGE_BACKEND=s3`, copy every object of the bucket **into another bucket, with its
metadata**. Do not copy the objects into a directory: Veytor stores a checksum in the metadata of
each object, a plain copy to a directory drops it, and then no file can be downloaded. These
commands use [rclone](https://rclone.org/); they create the bucket `<your bucket>-backup` if your
key may do that, else create it first.

```bash
(set -a; . "$HOME/veytor/veytor.env"; set +a
 S3=":s3,provider=Other,env_auth=true,endpoint='$S3_ENDPOINT',region=$S3_REGION:"
 rclone copy --metadata "$S3$S3_BUCKET" "$S3$S3_BUCKET-backup/$(basename "$BACKUP")")
```

A backup bucket in the same store is lost with the store. Keep it, or a second copy made the same
way, somewhere else.

A file that was uploaded after the dump started can be in the copy without a record in the dump.
Veytor does not know such a file after a restore, and never deletes it.

**The settings**, to a separate place:

```bash
mkdir -p "$HOME/veytor-keys"
cp "$HOME/veytor/veytor.env" "$HOME/veytor-keys/veytor-$(basename "$BACKUP").env"
```

The copy has the name of the backup in its name, so it does not replace an earlier copy.

Then move `$BACKUP` and the settings copy to another machine, each to its own place. Note the
name of the `$BACKUP` directory: the files in the backup bucket have the same name.

## Keep the list of erasures and withdrawals

The audit log holds one row for each completed erasure and each withdrawn consent. The rows hold
IDs and no names. Save them **on a schedule, to a place outside the database server**, and once
more right before a restore if the old database still answers. Create a directory for the script
and the lists, which only you can read:

```bash
mkdir -p "$HOME/veytor-list"
chmod 700 "$HOME/veytor-list"
```

Save this script as `$HOME/veytor-list/save-list.sh`:

```bash
#!/bin/sh
set -eu
umask 077
FILE="$HOME/veytor-list/erasures-and-withdrawals-$(date -u +%Y%m%dT%H%M%SZ).csv"
PGOPTIONS='-c default_transaction_read_only=on -c timezone=UTC' \
  psql -h localhost -U postgres -d veytor --csv -o "$FILE.part" -c "
    SELECT occurred_at, organization_id, business_unit_id,
           CASE WHEN subject->>'kind' = 'candidate' THEN subject->>'id' END AS candidate_id,
           action, details->>'purpose' AS purpose
    FROM audit_logs
    WHERE action IN ('consent.withdrawn', 'erasure.scheduled', 'erasure.completed',
                     'application.submissions_erased')
    ORDER BY occurred_at" && mv "$FILE.part" "$FILE"
```

Run it with `sh "$HOME/veytor-list/save-list.sh"`, by hand or from cron or a systemd timer. A
scheduled run cannot type a password: put the password in the
[password file](https://www.postgresql.org/docs/17/libpq-pgpass.html) `~/.pgpass` of the account
that runs the script, readable by that account only.

Each run writes a new file, with the UTC time of the run in its name. It gets the `.csv` name only
when `psql` succeeds. A `.part` file is a failed run: never use it. **Keep the earlier files**, and
copy each `.csv` file to another machine.

Run it as a superuser, or as another role with `BYPASSRLS`. The table has forced row-level
security: the owner role and the API role get no rows from this query, and no error. As a
superuser it returns the rows of every organization. It changes nothing.

**The list must be newer than the backup.** A request made after your last copy of the list is
lost with the database. Choose the schedule with that in mind: with a daily copy, you can lose up to
a day of requests.

## Restore

Restore with the Veytor version that made the backup. Update afterwards, as the
[release notes](../releases/v1.md) say.

### 1. Prepare the server

Install PostgreSQL 17 with the same or a later pgvector package, build the server and the web app
([Install Veytor](install.md), sections 1 and 2), and set up the reverse proxy. Do not create any
role or database, and do not start Veytor yet.

### 2. Keep people and providers out

The restored data still holds the people and consents that you have not repeated yet, and its queued
jobs run as soon as the server starts. Do all of this in the order below, before you start Veytor.

**Close the reverse proxy to everyone but yourself.** With Caddy, put the whole site inside a
`route` block, and refuse other addresses first. Use every address that you connect from, IPv4 and IPv6:

```caddy
ats.example.com {
	route {
		@others not remote_ip 203.0.113.7
		respond @others 503
		@api path /v1 /v1/* /healthz /readyz /openapi.json /mcp
		handle @api {
			reverse_proxy 127.0.0.1:8080 {
				flush_interval -1
			}
		}
		handle {
			root * /srv/veytor/frontend/dist/client
			try_files {path} /index.html
			file_server
		}
	}
}
```

**Start the proxy now, so that it gets its certificate.** The firewall rule below also stops Caddy
from reaching the certificate authority. For a public host name, point the name at this machine,
then start or reload Caddy with the closed configuration
([Reverse proxy and HTTPS](install.md#reverse-proxy-and-https)), and run this until it prints a
status code instead of a certificate or connection error:

```bash
curl -sS -o /dev/null -w '%{http_code}\n' https://ats.example.com/
```

On the machine itself it prints `503`, because the proxy refuses that address. That is expected.

**Block the connections that leave the server.** No setting holds everything:

- An organization that stored its own AI provider keeps using it while `LLM_PROVIDER` is unset.
- Queued webhook deliveries are sent whatever the settings say.

Use the firewall of the machine or of your host, and allow new outgoing connections only to the
database, the file store, the server's own port, and the proxy. This nftables example is for a
machine that runs nothing else, with the database and the proxy on the machine itself. Add one
`accept` line with the address and port of your file store, or of a database elsewhere:

```bash
sudo nft -f - <<'EOF'
table inet veytor_restore {
	chain out {
		type filter hook output priority filter; policy accept;
		ct direction reply accept
		meta l4proto icmpv6 accept
		meta l4proto { tcp, udp } th dport 53 accept
		udp dport 67 accept
		ip daddr 127.0.0.1 tcp dport { 443, 2019, 5432, 8080 } accept
		reject
	}
}
EOF
```

Port 2019 is the admin address of Caddy, which a reload of the proxy uses.

The rule also stops package updates, time synchronization, and a mail relay or AI model on the
same machine. Replies to your own SSH session still pass. A file store that runs on the same
machine may need `accept` lines for its internal ports too.

### 3. Restore the roles, the database, and the files

**Stop the schedule of `save-list.sh` first**, on every machine that runs it. The restored database
holds older rows than your newest list.

**(superuser)** Set `BACKUP` to the directory of the backup that you restore. The roles come first.
`psql` reports `role "postgres" already exists`; that error is expected.

```bash
BACKUP="$HOME/veytor-backup/20260131T020000Z"   # your directory
psql -h localhost -U postgres -d postgres -f "$BACKUP/roles.sql"
```

`roles.sql` also sets the passwords of the old server, the one of `postgres` included. From here
on, sign in as `postgres` with the old password.

Set `max_connections` as on a new installation ([Database](install.md#3-database)), and restart
PostgreSQL. Then create the database from the dump:

```bash
pg_restore -h localhost -U postgres -d postgres --create --exit-on-error "$BACKUP/veytor.dump"
```

**Reset the live updates of the pipeline board.** They compare transaction numbers of the PostgreSQL
server, and a new server counts from the start again. Without this step, every open board keeps
reloading, and can say "Not live: reconnecting", until the new server has passed the numbers of the
old one, which can take very long:

```bash
psql -h localhost -U postgres -d veytor -v ON_ERROR_STOP=1 --single-transaction \
  -c "DELETE FROM pipeline_events" \
  -c "DELETE FROM pipeline_event_horizons" \
  -c "UPDATE pipeline_event_frontier SET frontier = 0"
```

The last command prints `UPDATE 1`. These tables hold only notices for boards that were open, no
moves and no candidate data. Run this only while Veytor is stopped.

Put the settings file of that backup back, readable only by the account that runs the server:

```bash
mkdir -p "$HOME/veytor"
chmod 700 "$HOME/veytor"
(umask 077; cp "$HOME/veytor-keys/veytor-$(basename "$BACKUP").env" "$HOME/veytor/veytor.env")
```

Then edit `$HOME/veytor/veytor.env`: put `#` in front of the `EMAIL_BACKEND` and `LLM_PROVIDER`
lines. Without `EMAIL_BACKEND`, queued confirmation emails of applications stay queued. The
firewall holds the rest.

Put the files back. With `STORAGE_BACKEND=local`, into an empty or missing `STORAGE_LOCAL_ROOT`:

```bash
(set -a; . "$HOME/veytor/veytor.env"; set +a
 mkdir -p "$STORAGE_LOCAL_ROOT" && cp -a "$BACKUP/files/." "$STORAGE_LOCAL_ROOT/")
```

With `STORAGE_BACKEND=s3`, from the backup bucket into an empty bucket:

```bash
(set -a; . "$HOME/veytor/veytor.env"; set +a
 S3=":s3,provider=Other,env_auth=true,endpoint='$S3_ENDPOINT',region=$S3_REGION:"
 rclone copy --metadata "$S3$S3_BUCKET-backup/$(basename "$BACKUP")" "$S3$S3_BUCKET")
```

### 4. Start

Do not run `ats-api migrate`: the dump already has the schema. The proxy already runs. Start the
server ([Start](install.md#6-start)). Then, **from your own computer**, one with an address in the
proxy rule, check `/healthz` and `/readyz` as in
[Check it](install.md#7-check-it), and download one resume in the app.

Jobs that need an outside service now fail or wait. A resume parse that is tried while the
connections are blocked can end as failed; staff then start a new parse.

The live updates of the pipeline board compare transaction numbers of the PostgreSQL server. When
the server starts, and every minute after, Veytor drops the stored ones that are ahead of this
server's numbers and logs one warning with their counts. Boards that were open reload once. These
rows are only notices for open boards: no move and no candidate data is lost.

### 5. Repeat the erasures and withdrawals

Take your newest `.csv` file **that was made from the old installation**, not one made after the
restore; the name says when it was made. Take its rows that are **later than the start of the backup**. To see which
organization each `organization_id` is:

```bash
psql -h localhost -U postgres -d veytor -c "SELECT id, slug FROM organizations ORDER BY slug"
```

Only an owner or an admin of each organization can do the following; an API key cannot. Use their
accounts, or add their addresses to the proxy rule of step 2 and let them do it.

Do the withdrawals first, then the erasures:

| `action` | What to do |
| :--- | :--- |
| `consent.withdrawn` | Record the withdrawal of that `purpose` for the candidate. |
| `erasure.completed`, `erasure.scheduled` | Erase the candidate. Where a legal hold applies, Veytor schedules the erasure again. |
| `application.submissions_erased` | A user erased the unconfirmed applications of one email address. The row does not hold the address: ask the organization for it, and erase again, as below. |

Do all of this from your own computer, not on the server: there the firewall and the proxy refuse
your host name.

The candidate's page has both actions. The page's address contains the `business_unit_id` and the
`candidate_id` of the row. To use the API instead, sign in with your own origin and account:

```bash
ORIGIN=https://ats.example.com
read -rs PASSWORD   # type the password, then Enter
printf '{"organization_slug":"acme","email":"owner@example.com","password":"%s"}' "$PASSWORD" |
  curl -sS -c cookies.txt -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
    --data-binary @- "$ORIGIN/v1/auth/sessions"
unset PASSWORD
```

Then, for each row, with the IDs of the row:

```bash
UNIT=00000000-0000-0000-0000-000000000000        # business_unit_id
CANDIDATE=00000000-0000-0000-0000-000000000000   # candidate_id
PURPOSE=ai_scoring   # purpose, for a consent.withdrawn row
CANDIDATE_URL="$ORIGIN/v1/business-units/$UNIT/candidates/$CANDIDATE"

# consent.withdrawn: set PURPOSE to the row's purpose; received_on is the day of occurred_at
curl -sS -b cookies.txt -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  --data '{"received_via":"other","received_on":"2026-01-31","identity_checked":true}' \
  "$CANDIDATE_URL/consents/$PURPOSE/withdrawal"

# erasure.completed or erasure.scheduled
curl -sS -b cookies.txt -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  --data '{"confirm":true}' "$CANDIDATE_URL/erasure"
```

For an `application.submissions_erased` row, with the address that the organization gives you:

```bash
curl -sS -b cookies.txt -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  --data '{"email":"person@example.com","identity_checked":true}' \
  "$ORIGIN/v1/privacy/application-submission-erasures"
```

Do this before step 6. Else the application is back, and its confirmation email can be sent.

Delete `cookies.txt` when you are done. A `404` means that the restored data does not have the
candidate, who was created after the backup.

A `409` from an erasure means that a request of that candidate still waits for an identity check.
Record that check, then repeat the erasure. On the candidate's page, use **Record identity check**
at the waiting request. With the API, find the request's `id` by its `candidate_id` in the first
call, and put it into the second:

```bash
curl -sS -b cookies.txt \
  "$ORIGIN/v1/business-units/$UNIT/privacy-requests?status=awaiting_identity_check&kind=erasure"

REQUEST=00000000-0000-0000-0000-000000000000   # id of the waiting request
curl -sS -b cookies.txt -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  --data '{"identity_checked":true}' \
  "$ORIGIN/v1/business-units/$UNIT/privacy-requests/$REQUEST/identity-check"
```

**Without a list that is newer than the backup**, the requests made after it cannot be found in the
restored data. Tell each organization the time span, from the start of the backup to the moment the
old database stopped, so that it can check its own records.

Also check what else went back in time: team members that were removed, API keys that were revoked,
and passwords that were changed after the backup are as they were at the backup.

### 6. Open the installation

1. Take the `#` away from `EMAIL_BACKEND` and `LLM_PROVIDER`.
2. Remove the firewall rule: `sudo nft delete table inet veytor_restore`.
3. Restart the server.
4. Put the usual proxy configuration back, and reload the proxy.
5. Start the schedule of `save-list.sh` again.

## What a restore sends again

The restored installation does not know what the old one did after the backup.

- **Webhooks:** a delivery that was waiting in the dump is sent, also when the old installation sent
  it meanwhile. It has the same event and delivery IDs, so a receiver can drop the repeat. A delivery
  that used all its attempts while the connections were blocked stays failed.
- **Emails:** a confirmation email that was waiting in the dump is sent once `EMAIL_BACKEND` is
  back, also when the old installation sent it meanwhile, or its application was erased after the
  backup and you have not erased it again.

## Back to an earlier version

After an update, the only way back is to restore the backup that you took before it, with the old
build. Never start an older build on a database that a newer one has updated. From version 1.0.0
on, the server refuses to start on such a database and names a migration that it does not know. A
build from before 1.0.0 can start on it, so do not rely on the refusal there.

Before you restore, read [Before you roll back](inbound-email.md#6-before-you-roll-back) if you
receive resumes by email.

## Not tested

The procedure was tested on a small installation, with two database roles and both kinds of file
storage, and once without data with one role. These were not tested:

- a large database or file store;
- point-in-time recovery, and backups by file system snapshot;
- the [protected layout](database.md#assessment-signing-registry-and-maintenance-gate);
- a public host name and its certificate;
- the Enterprise build;
- emails other than application confirmations that wait during a restore, and WhatsApp messages.
