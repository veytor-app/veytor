# Install Veytor

This page takes you from a checkout of the repository to a running installation: one API process,
the web app, a reverse proxy with HTTPS, and a PostgreSQL database. Run the commands in the order
of the page, from the root of the checkout unless a step says otherwise. Commands marked
**(superuser)** need a PostgreSQL superuser.

Read the [v1 release notes](../releases/v1.md) and the [1.1.0 release notes](../releases/v1.1.md),
which build on them, first.

## 1. What you need

- **Linux** with kernel 6.2 or later and Landlock enabled. Without it, Veytor cannot read
  resumes. See [Resume extraction](resume-extraction.md).
- **PostgreSQL 17** with **pgvector 0.8.0 or later**, and `psql`.
- **To build:** Rust 1.89 or later (`rust-version` in `Cargo.toml`), a C compiler, Node.js 24 or
  later, and the pnpm version in the `packageManager` field of `frontend/package.json`.
- **File storage:** a local directory, or an S3-compatible store.
- **Email:** an SMTP server or a [Resend](https://resend.com/) account. You can start without it,
  but then Veytor sends no invitation, password reset, or candidate email.
- **A reverse proxy** that serves HTTPS. The example below uses [Caddy](https://caddyserver.com/).
- `openssl`, to make keys.

## 2. Build

Build one of the two servers. The Community server is `ats-api`:

```bash
cargo build --locked --release -p ats-api --no-default-features --bin ats-api
```

The Enterprise server is `veytor-ee`. It takes the same commands, so use `veytor-ee` wherever this
page says `ats-api`. Its Enterprise features need a [license key](enterprise-license.md), and
**version 1.1.0 rejects every license key**, so it runs with the Community features:

```bash
cargo build --locked --release -p ats-ee --features enterprise --bin veytor-ee
```

Then build the web app:

```bash
pnpm --dir frontend install --frozen-lockfile
pnpm --dir frontend build
```

The server is in `target/release/`. The web app is the static files in `frontend/dist/client`;
serve that directory only.

## 3. Database

Choose a layout before you start. [Database roles](database.md) explains the difference. Both
layouts on this page are what that page calls the tenant-schema-only layout, not the protected
layout.

- **Two roles**, for production: `talvoro_owner` owns the tables and runs the migrations, and
  `talvoro_api` runs the server.
- **One role**, for evaluation: `talvoro_owner` does both. The server logs a warning at every
  start, because it could change the records that are meant to be append-only.

Both layouts need the pgvector extension, which only a superuser can create. PostgreSQL's usual
limit of 100 connections is too low: one server process can open 230. **(superuser)** Raise the
limit, then restart PostgreSQL. [Connections](database.md#connections) shows how to size it.

```sql
ALTER SYSTEM SET max_connections = 250;
```

Use generated passwords of letters and digits (`openssl rand -hex 24`), so that they need no
escaping in a connection URL.

### One role

**(superuser)** In `psql`:

```sql
CREATE ROLE talvoro_owner LOGIN NOSUPERUSER NOBYPASSRLS;
\password talvoro_owner
CREATE DATABASE veytor OWNER talvoro_owner;
CREATE ROLE talvoro_search_owner NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOINHERIT BYPASSRLS;
GRANT talvoro_search_owner TO talvoro_owner WITH INHERIT FALSE, SET TRUE;
\connect veytor
CREATE EXTENSION vector;
```

The role `talvoro_search_owner` cannot log in. It keeps the candidate search fast.

### Two roles

1. **(superuser)** Run the first two SQL blocks of
   [Setting up the two roles](database.md#setting-up-the-two-roles): the one that creates
   `talvoro_owner`, `talvoro_api`, and the database, with your own passwords, and the one that
   creates `talvoro_search_owner`.
2. **(superuser)** Connect to the new database and create the extension:

   ```sql
   \connect veytor
   CREATE EXTENSION vector;
   ```

3. **(superuser)** Optional, and before the first migration: create the role of
   [The talent index role](database.md#the-talent-index-role), with your own password. Without it,
   talent search is correct but slower for large pools.
4. As `talvoro_owner` (`psql -h localhost -U talvoro_owner veytor`), run the SQL block of
   [Setting up the two roles](database.md#setting-up-the-two-roles) that begins with
   `GRANT USAGE ON SCHEMA public`. If your database is not at `localhost:5432`, change the host in
   the `psql` command, and add `-p` with the port if it is not 5432.

## 4. Settings

Keep the settings in a directory outside the checkout that only the account running the server can
read. These commands create it, with a directory for files and new keys:

```bash
mkdir -p "$HOME/veytor/files"
chmod 700 "$HOME/veytor"
(umask 077; cat > "$HOME/veytor/veytor.env" <<EOF
DATABASE_URL=postgres://talvoro_owner:DB_PASSWORD@localhost:5432/veytor
PUBLIC_ORIGIN=https://ats.example.com
VEYTOR_LISTEN_ADDR=127.0.0.1:8080
TRUSTED_PROXY_CIDRS=127.0.0.1/32
IDENTITY_DIGEST_KEY=$(openssl rand -base64 32)
SPAM_NETWORK_KEY=$(openssl rand -base64 32)
PIPELINE_CURSOR_KEY=$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')
OFFER_LINK_KEY=$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')
SCHEDULING_LINK_KEY=$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')
TALENT_SEARCH_CURSOR_KEY=$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')
SECRETS_ENCRYPTION_KEYS=1:$(openssl rand -base64 32)
STORAGE_BACKEND=local
STORAGE_LOCAL_ROOT=$HOME/veytor/files
STORAGE_SIGNING_KEY=$(openssl rand -base64 32)
EOF
)
```

Then edit `$HOME/veytor/veytor.env`:

- In `DATABASE_URL`, put the password of the role in place of `DB_PASSWORD`, and your database
  host and port. **With two roles**, also change the user to `talvoro_api`, and add the line
  `VEYTOR_MIGRATE_ON_START=false`.
- With `veytor-ee`, the line `VEYTOR_LICENSE_KEY=...` sets your
  [license key](enterprise-license.md#setting-the-key). Leave it out with version 1.1.0, which
  rejects every key.
- Set `PUBLIC_ORIGIN` to the address people type in the browser, without a path.
- Add the line `WEB_APP_SHELL_PATH=` with the absolute path of `frontend/dist/client/index.html`,
  in the directory that your [proxy](#reverse-proxy-and-https) serves, so that the server can
  render the public careers pages. The account that runs the server must be able to read the file,
  and it must come from the same release as the server. See
  [Careers pages](configuration.md#careers-pages).

Keep a backup of this file. The identity digest key cannot be replaced, and a database cannot
start with another one. [Back up and restore](backup.md) says what else belongs to a backup. [Configuration](configuration.md) describes every setting.

## 5. Migrate and create the first organization

The `migrate` and `psql` commands of this section use `localhost:5432`. If your database is
elsewhere, change the host and port in them too.

**With one role**, load the settings and migrate:

```bash
set -a; . "$HOME/veytor/veytor.env"; set +a
./target/release/ats-api migrate
```

**With two roles**, migrate as the owner. The owner's URL stays out of the server's settings:

```bash
set -a; . "$HOME/veytor/veytor.env"; set +a
read -rs OWNER_DB_PASSWORD   # type the password of talvoro_owner, then Enter
DATABASE_URL="postgres://talvoro_owner:$OWNER_DB_PASSWORD@localhost:5432/veytor" \
  ./target/release/ats-api migrate
unset OWNER_DB_PASSWORD
```

Then, as `talvoro_owner` (`psql -h localhost -U talvoro_owner veytor`), run the SQL block of
[Setting up the two roles](database.md#setting-up-the-two-roles) that follows the `migrate`
command, and the one of [Job queue grants](database.md#job-queue-grants-tenant-schema-only-layout-only).

**Both layouts:** create the first organization and its owner. Change the four values. The slug is
the short name that people type to sign in. The country is a two-letter ISO code. The password
must have 12 to 128 characters; the command reads it from standard input.

```bash
read -rs OWNER_PASSWORD   # type a password for the owner account, then Enter
printf '%s\n' "$OWNER_PASSWORD" | ./target/release/ats-api bootstrap \
  --org-slug acme --org-name "Acme" --country US \
  --owner-email owner@example.com --owner-name "Ada Owner"
unset OWNER_PASSWORD
```

**With `veytor-ee` and a license** (not with version 1.1.0, which rejects every key), add
`--org-id <uuid>` to the `bootstrap` command, with the organization ID that the license was issued
for. Without it, the organization gets a random ID and
the license does not apply to it. See
[Several organizations](enterprise-license.md#several-organizations).

It prints `organization_id=...` and `slug=acme`, and also creates the first business unit.

## 6. Start

```bash
set -a; . "$HOME/veytor/veytor.env"; set +a
./target/release/ats-api serve
```

The server runs in the foreground and logs to standard error. In production, run it under your
service manager, with these settings in its environment, and allow it
[at least 60 seconds to stop](configuration.md#stopping-the-server).

### Reverse proxy and HTTPS

The web app and the API share one origin. The proxy serves the files of the web app, answers any
unknown path with `index.html`, and forwards the
[API paths](configuration.md#reverse-proxy-paths) to the server. HTTPS is required: browsers
refuse the session cookie without it.

Save this as `Caddyfile`, with your host name and the absolute path of `frontend/dist/client`:

```caddy
ats.example.com {
	@api path /v1 /v1/* /healthz /readyz /openapi.json /mcp /careers /careers/* /robots.txt /sitemap.xml /llms.txt /llms-full.txt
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
```

```bash
caddy run --config Caddyfile --adapter caddyfile
```

The Debian and Ubuntu package of Caddy starts it as a service at once, and `caddy run` can then
fail because an address is already in use. To run Caddy by hand, stop that service first:
`sudo systemctl stop caddy`.

For a public host name, Caddy gets the certificate itself: point the name at this machine and
open ports 80 and 443. Linux does not let an ordinary user listen on these ports, so the command
above fails with `bind: permission denied`. Use one of these:

- **To run it by hand,** first allow the Caddy binary to use these ports:
  `sudo setcap cap_net_bind_service=+ep "$(command -v caddy)"`. Run it again after each upgrade
  of Caddy.
- **In production,** run the service that the [Caddy package](https://caddyserver.com/docs/install)
  installs. Put your configuration in `/etc/caddy/Caddyfile` and run `sudo systemctl reload caddy`.
  The service runs as the user `caddy`, which must be able to read `frontend/dist/client` and every
  directory above it. It often cannot read a checkout in a home directory, so copy that directory
  to a place such as `/srv/veytor/frontend/dist/client` and use that path.

**To try it on one machine** without a host name, make `localhost:8443` the first line of the site
block, set `PUBLIC_ORIGIN=https://localhost:8443`, and restart both processes. Add this block at
the top of the `Caddyfile`, so that Caddy does not also need port 80:

```caddy
{
	auto_https disable_redirects
}
```

Caddy signs this certificate itself, so your browser warns about it until you trust Caddy's local
authority (`caddy trust`).

### Updating from 1.0.0

Cookie and header names changed from `talvoro` to `veytor` (ADR 0019). The update signs nobody out: the new release accepts the 1.0.0 names until 2.0. If a reverse proxy, firewall or log rule names one of these cookies or headers, add the new name before the update and keep the old one.

Follow the steps in the [1.1.0 release notes](../releases/v1.1.md#update-from-100), in their
order. This section explains the web app and the proxy.

Build the new server and web app in a new directory. A build in the checkout that 1.0.0 runs from
replaces its server program, and also its web app if the proxy serves that directory.

The server now renders the public careers pages and serves the discovery files. Before the
update, set `WEB_APP_SHELL_PATH` to the absolute path of `index.html` in the directory that the
proxy serves, as in [step 4](#4-settings). Do not change the proxy paths yet:
1.0.0 does not serve them, so every public job page and application form would answer `404`.

Replace every instance of 1.0.0 at the same time. A 1.0.0 instance does not read a cookie that a newer instance set, so with both behind one address, a user who signs in during the update can be asked to sign in again.

While every instance is stopped, replace the web app that the proxy serves. The server and the web
app must come from the same release. With the old files, people keep the 1.0.0 web app, or, when
`WEB_APP_SHELL_PATH` names a different build, get careers pages and an application form without
script and style. If the proxy serves a copy, run this from the root of the new checkout, with your
own path, as a user who can write in both `/srv/veytor` and `/srv/veytor/frontend/dist`:

```bash
mv /srv/veytor/frontend/dist/client /srv/veytor/client-1.0.0 &&
  cp -r frontend/dist/client /srv/veytor/frontend/dist/client
```

The proxy and the server must be able to read the new files. If the proxy serves a checkout
directly, change its `root` to the `frontend/dist/client` of the new checkout instead, and set
`WEB_APP_SHELL_PATH` to the `index.html` there.

After every instance runs the new build, forward `/careers`, `/careers/*`, `/robots.txt`,
`/sitemap.xml`, `/llms.txt` and `/llms-full.txt` to the server, as in
[Reverse proxy and HTTPS](#reverse-proxy-and-https). See
[Reverse proxy paths](configuration.md#reverse-proxy-paths), and read there which of these files
name your organizations. A proxy that forwards `/careers/*` to a server without
`WEB_APP_SHELL_PATH` makes the application form answer `503`.

Then check the web app in two steps, on every proxy. With a certificate that Caddy signed, add `-k`
to every `curl` command of both steps: without it they print `curl: (60)` and check nothing.

First, from the root of the new checkout and with your own origin, compare what the proxy serves
with the new build:

```bash
origin=https://ats.example.com
curl -fsS "$origin/" | cmp - frontend/dist/client/index.html && echo "new web app"
```

If `curl` shows no error and `new web app` is missing, the proxy still serves other files: replace
the web app as above and restart the server.

Second, check that the proxy has the files that the careers pages name. Use the slug of an
organization with a published career site or an open job:

```bash
curl -fsS "$origin/careers/acme" | grep -oE '/assets/[^"]+\.(js|css)' | sort -u |
  while read -r file; do curl -sS -o /dev/null -w "%{content_type} $file\n" "$origin$file"; done
```

Each line must start with a JavaScript or CSS type. `text/html` means that the page names files of
another build: the proxy serves old files, or `WEB_APP_SHELL_PATH` names an old `index.html`. No
line and no `curl` error means that the page has no scripts.

If you return to 1.0.0, people who signed in since the update sign in again, and the theme, the
language, and the active unit go back to their defaults. Returning is more than a change of build:
restore the backup that you took before the update and run it with the old server and the old web
app, as [Back to an earlier version](backup.md#back-to-an-earlier-version) describes. Also remove the
paths above from the proxy, or the public job pages and application forms answer `404`.

To put the old web app back when the proxy serves a copy, move the new one away first, with every
instance stopped. If the new directory is still there, `mv` puts the old one inside it, and the
proxy keeps serving the new web app:

```bash
mv /srv/veytor/frontend/dist/client /srv/veytor/client-1.1.0 &&
  mv /srv/veytor/client-1.0.0 /srv/veytor/frontend/dist/client
```

If the proxy serves a checkout directly, change its `root` back to the `frontend/dist/client` of the
1.0.0 checkout.

## 7. Check it

Use your own origin.

1. `curl https://ats.example.com/healthz` answers `{"status":"ok"}`.
2. `curl https://ats.example.com/readyz` answers `"status":"ready"`, with `database`,
   `migrations`, and `storage` passing. With a certificate that Caddy signed, add `-k`.
3. Open the origin in a browser. Sign in with the organization slug, the email, and the password of
   step 5.
4. Open **Jobs**, choose **New job**, type a title, and choose **Create draft**.
5. Fill in the contract type, the description, and at least one criterion. Each criterion has a
   weight, and the weights must total 100; **Normalize to 100** does this for you. For a job in the
   United States, also choose a state and enter a salary range and period, which some state laws require.
   Choose **Save draft**.
6. Choose **Submit for approval**, then **Approve**. The owner can approve their own job.
7. Choose **View public job**. The page that opens is public: it works without signing in.

## 8. Optional parts

- **Talent index executor:** builds the indexes of large talent pools. See
  [Run the index executor](database.md#run-the-index-executor).
- **Email:** set `EMAIL_BACKEND` and its settings. See [Email](configuration.md#email).
- **S3 storage:** replace the three `STORAGE_` lines. See
  [Object storage](configuration.md#object-storage).
- **LLM provider:** each organization adds its own in **Settings > AI provider**. See
  [LLM provider](configuration.md#llm-provider).
- **Calendar connections:** register your own Google or Microsoft client, so that interviewers
  can connect their calendars. See [Calendar providers](configuration.md#calendar-providers).

For a later version, follow [Upgrading an installation](configuration.md#upgrading-an-installation)
and the release notes.
