# ADR 0025: The API serves the first HTML of the public careers pages

- **Status:** Accepted
- **Date:** 2026-12-28
- **Spec:** `docs/specs/career-builder-v2.md`
- **Replaces:** ADR 0001 for `/careers/*`, and decision A8 of ADR 0014 where it leaves JSON-LD to the single-page app.
- **Amends:** ADR 0005 §2, for the HTML and Markdown job routes only.

## Context

ADR 0001 made the web app a static single-page app because it sits behind sign-in. The careers pages do not. Job search engines and AI assistants read them, and many run no JavaScript. Today they get an empty shell, and a job that does not exist answers `200`.

There is still no Node.js server in production. `ats-api` already holds every value that these pages show.

## Decision

### 1. `ats-api` answers `/careers/*` and the root discovery files

The reverse proxy forwards `/careers/*`, `/robots.txt`, `/sitemap.xml`, `/llms.txt` and `/llms-full.txt` to `ats-api`. All other paths of the web app stay static files, as ADR 0001 says. The new routes are pages and files, not API operations: they are outside `/v1` and not in the OpenAPI document.

- `/careers/{org}`, `/careers/{org}/{careerSiteSlug}` and `/careers/{org}/jobs/{jobId}` are rendered.
- Every other page under `/careers/`, such as the application form, is the unchanged shell with `X-Robots-Tag: noindex`.

Everybody gets the same bytes. No code reads the user agent.

### 2. The built shell is a file that the API reads

`WEB_APP_SHELL_PATH` names the `index.html` that the frontend build writes.

- **Set, but the file is missing, unreadable or not a shell:** the server does not start, and the error names the setting. A wrong path must not become an empty careers page.
- **Unset:** the server starts and logs one warning. The three rendered pages are served without scripts, and the pages that need the web app answer `503`.
- **A new build:** asset names change with every build, so an old shell points to files that are gone. On each request the API compares the file's modification time and size, and loads it again when they changed. When that fails, it keeps the last good copy and logs an error.

The API does not serve the other built files. An embedded copy of the frontend in the server binary was rejected: it ties two builds together and changes every deployment.

### 3. The server page is one element that the web app removes

The web app hydrates the whole document, and there is no root element to fill. The server therefore changes values in `<head>` and adds one element, `<div id="server-page">`, as the first child of `<body>`. It holds the readable content and, for an open job, the `JobPosting` script.

- The web app shows that element until its own page has rendered data, an error or its not-found state. Then it removes it, before the browser paints.
- The script goes away with it, when the app renders its own from the same API value. So a page never has two `JobPosting` scripts.
- The app sets the same title, description, Open Graph values and canonical link as the server, so hydration changes nothing that a search engine reads.
- The stylesheet of the build holds only the classes the frontend uses. The server page brings its own small `<style>`, and uses no class of the build.

React hydration of a server-rendered component tree was rejected: it needs a JavaScript runtime in production, or a second copy of every component.

### 4. Status codes

| Case | Status | Body |
|---|---|---|
| An open job, a published site, an organization that has either | `200` | The rendered page |
| A `closed` or `filled` job that has been public | `410` | A page without scripts that says the job has closed |
| Everything else | `404` | The unchanged shell with `noindex` |

- **`410` amends ADR 0005 §2.** It needs all of these: `opened_at` is set, the job belongs to the organization of the slug, and its unit is not archived. It tells a visitor only what was public before. The page shows no title or other content of the job. It links to the organization's open jobs only when the organization still has an open job or a published site.
- **`404` stays one answer.** A draft, a job in approval, an unpublished job, another organization's job, a malformed ID and an unknown ID get identical bytes. The app then shows its own not-found page in the visitor's language.
- **The JSON API does not change.** It keeps its `404` for every job that is not open.
- **`valid_through`:** after that time the page stays `200`, without `JobPosting`, and the job leaves the feed and the sitemap. The job stays open.

The status is read by a named function of `jobs::public` in a `PublicReadTx`. Of a job that is not open it reads the status, `opened_at`, the language and the unit's `archived_at`, and nothing else.

### 5. Escaping has one home

`ats-core` holds one module with one function per context: HTML text, HTML attribute, JSON inside a script element, Markdown and YAML. A page builder never writes a stored value without one of them. Each has a property test. XML keeps the writer of ADR 0014 A8.

Fixed texts follow the language of the job or the site, and live in `country_packs/generic/`.

### 6. Content security policy

The HTML that `ats-api` serves has this policy:

```
default-src 'self'; script-src 'self' <hashes>; style-src 'self' 'unsafe-inline';
img-src 'self' https: data: blob:; media-src 'self' blob:; font-src 'self' data:;
connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self';
frame-ancestors 'self'
```

- The hashes are the SHA-256 of each inline script of the loaded shell, computed when the shell is loaded. A script that a stored value could add has no hash and does not run.
- `'unsafe-inline'` for styles stays, because the theme of a career site is set with style attributes. Theme values are closed enums and one checked color.
- `font-src data:` is needed because the build writes small font files into its stylesheet.
- `img-src https:` is needed for logos, which organizations host themselves.
- `connect-src 'self'` holds because the web app and the API share one origin (ADR 0003 §3).
- `frame-ancestors 'self'` means that another website cannot show the application form in a frame. The release notes say so.

The responses also have `X-Content-Type-Options: nosniff` and `Referrer-Policy: strict-origin-when-cross-origin`. The API sends no policy for pages that the static file server delivers.

### 7. Caching

- Rendered pages, `404`, `410` and the Markdown job page: `Cache-Control: no-cache`. An unpublished job disappears at once.
- Shell-only pages under `/careers/`: `no-store`. Their address can hold a token.
- `robots.txt`, sitemaps, llms files and the feed: `public, max-age=300`.

### 8. The root files read one system-scope lookup

`/sitemap.xml`, `/llms.txt` and `/llms-full.txt` cover all organizations, and row-level security shows a transaction only one. One named system-scope function (ADR 0003 §1) in `organizations` returns the slug, the public name and the last public change of each organization that has an open job in an active unit or a published site. It returns nothing else, and no other caller uses it. An organization with neither is not listed.

- The process keeps the result for 60 seconds, and one request at a time refreshes it. So requests to a root file cannot load the database.
- It returns at most 50,000 organizations, the limit of one sitemap index.
- Everything about one organization is read through `PublicReadTx`, as today.

An installation that must not show which organizations it hosts can leave the root paths out of its reverse proxy. The files of each organization work without them.

### 9. What the files hold

- **Root `/llms-full.txt`** is an index: one link to each organization's `llms-full.txt`. The full text of all organizations in one file has no useful size limit.
- **`/careers/{org}/llms-full.txt`** has the newest open jobs, and stops before a job that would take it over 5 MiB. It then says that the list goes on and links to `/careers/{org}/llms.txt`.
- **`/careers/{org}/sitemap.xml`** has at most 50,000 addresses, the limit of the format.
- **`robots.txt`** disallows the staff app, sign-in, the application and confirmation pages, the privacy portal, booking, offers and screening. A page with a token in its address is in no file.
- **`.md`:** `/careers/{org}/jobs/{jobId}.md`, and the job page with `Accept: text/markdown`, are the same document. Both forms of the job page send `Vary: Accept`. The status rules of section 4 apply.

Absolute addresses come from `PUBLIC_ORIGIN`. Without it, pages have no canonical link, and the files that consist of absolute addresses answer `404`; `robots.txt` leaves out its `Sitemap` line.

## Consequences

- Operators have to change their reverse proxy and set `WEB_APP_SHELL_PATH` when they update to 1.1.0. Without the proxy change, the careers pages work as in 1.0.0.
- `ats-api` must be able to read one file of the frontend build. The two must come from the same release.
- The careers pages depend on the API for their first HTML. When it is down, they are too; before, the visitor got a shell that could not load any job.
- The title and description rules exist in Rust and in TypeScript. Both test suites hold the same cases.
- Server rendering of any other part of the web app needs a new ADR.
