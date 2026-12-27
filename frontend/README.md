# Veytor frontend

The recruiter app: React 19, TypeScript (`strict`), TanStack Start in SPA/static mode, TanStack Router, Tailwind CSS v4, `shadcn/ui` (`new-york`), `i18next`, Biome, Vitest, and Playwright. It follows `docs/design/FRONTEND_GUIDELINES.md`, `docs/design/BRAND_GUIDELINES.md`, and the spec in `docs/specs/frontend-bootstrap.md`.

## Requirements

- Node.js 24 or later.
- pnpm `12.21.0` (pinned in `packageManager`; `corepack enable` picks it up).

## Scripts

Run them from the repository root with `pnpm --dir frontend <script>`, or from `frontend/` with `pnpm <script>`.

| Script | What it does |
| :--- | :--- |
| `dev` | Vite dev server with hot reload. |
| `build` | Static production build in `dist/client/` (see ADR 0001). |
| `preview` | Serves the production build through Vite. |
| `typecheck` | `tsc --noEmit` in strict mode. |
| `lint` | `biome check` (format, lint, import order) with the repository-root `biome.json`. |
| `test` | Vitest unit tests: locale bundles, design rules, legacy template strings, preferences, the API client, the session and its redirects, the auth form schemas, the one-origin dev proxy, and the generated API types drift check. |
| `generate:api` | Regenerates `src/lib/api-types.gen.ts` from `../openapi/openapi.json` with `openapi-typescript`. Run it and commit the result whenever the OpenAPI document changes; `test` fails until you do. |
| `e2e` | Playwright E2E against the built app served as static files. Run `build` first. |

E2E runs every scenario in four projects: `en-US-light`, `en-US-dark`, `pt-BR-light`, `pt-BR-dark`. It reads `WEB_PORT` (default `4173`) and `PLAYWRIGHT_BASE_URL`, and records a video of every test in `test-results/`. The app shell calls the API's `/readyz`, so E2E also starts the Community Edition API (`cargo run -p ats-api`) on `API_PORT` (default `8080`) against `DATABASE_URL`, which must point at a dedicated test database. The static server forwards the API's paths to that API, the way a same-origin deployment does. Every app page needs a session, so a global setup (`e2e/support/global-setup.ts`) migrates the test database and creates one organization per project with `ats-api bootstrap`, the owner's password on standard input; the API's `PUBLIC_ORIGIN` is the static server's origin. Each project gets a second organization for the isolation scenarios between organizations. Invitation and password reset emails go to a local Mailpit, which must be running: E2E reads `MAILPIT_SMTP_PORT` (the API sends there over plain SMTP) and `MAILPIT_HTTP_PORT` (the scenarios read the emailed links there, by recipient). The API trusts the static server as its reverse proxy (`TRUSTED_PROXY_CIDRS`), so a scenario that asks for password reset emails sends a client address of its own in `X-Forwarded-For`, and the per-address limits count that scenario alone.

## Configuration

Copy `.env.example` to `.env.local` to override it. `VITE_API_BASE_URL` is the base URL of the Veytor API, absolute or a path on the app's origin. When it is unset, the API client sends requests to the app's own origin. Vite inlines it at build time.

The app and the API share one origin (ADR 0003 §3): `vite dev` and `vite preview` forward `/v1` and everything under it, `/healthz`, `/readyz`, `/openapi.json`, and `/mcp` to the API at `API_BASE_URL`, or at `http://127.0.0.1:$API_PORT` (default port `8080`), with `Origin`, `Cookie`, and `Set-Cookie` unchanged and CORS off (`scripts/api-proxy.ts`). Set the API's `PUBLIC_ORIGIN` to the Vite server's origin, for example `http://localhost:3000`, so its `Origin` check accepts sign-in.

Sessions (`src/lib/session.ts`): every app-shell route checks `GET /v1/me` before it renders and sends a signed-out visitor to `/auth/sign-in?redirect=<path>`; a `401 unauthenticated` from any API call while signed in does the same, once. There is no sign-up page: accounts come from `ats-api bootstrap` and, later, invitations.

The API client is typed by `src/lib/api-types.gen.ts`, generated from the OpenAPI document: a path or method the document does not list fails `typecheck`. It turns RFC 7807 Problem Details responses into a typed `ApiError` (`type`, `title`, `status`, `detail`, `instance`, `trace_id`). Other error responses and network failures become an `ApiError` with a generic `type`. React Query wraps the app with a 30 second stale time and retries a failed query at most twice, and only for network errors, 408, 429, and 5xx responses.

## Layout

| Path | Contents |
| :--- | :--- |
| `src/routes/` | File-based routes. `_app.tsx` is the app shell layout; `_app/$.tsx` catches unknown paths; `auth.tsx` is the auth layout of `/auth/*`. |
| `src/components/shell/` | App shell: sidebar, header, breadcrumb, locale switcher, empty state, not-found page. |
| `src/components/auth/` | Auth layout and the sign-in, sign-up, and forgot-password form shells (`react-hook-form` + `zod`). They send nothing. |
| `src/components/theme/` | Theme provider and toggle. |
| `src/components/ui/` | `shadcn/ui` primitives (`new-york`), added with `pnpm dlx shadcn@latest add`. |
| `src/lib/` | i18n setup, persisted preferences and the pre-paint boot script, the typed API client (`api-client.ts`) and its generated types (`api-types.gen.ts`, never edited by hand), the session and its guards (`session.ts`, `safe-redirect.ts`), the readiness probe (`readiness.ts`), the React Query client defaults (`query-client.ts`), utilities. |
| `src/locales/` | Locale bundles (`en-US.json`, `pt-BR.json`): the only files with non-English text. |
| `src/styles/` | `tokens.css` (the design tokens of The Overlap, source of truth) and `app.css` (self-hosted fonts). |
| `e2e/` | Playwright specs, audits, the static server, and the legacy template strings fixture. |
| `tests/` | Repository-level unit tests that scan the source tree. |

Brand assets are served from `../assets/brand/` (Vite `publicDir`) exactly as shipped.

## Upstream template

Bootstrapped from [`arhamkhnz/tanstack-shadcn-admin-dashboard`](https://github.com/arhamkhnz/tanstack-shadcn-admin-dashboard) (MIT) at commit `868b59e5bab6beec29c7a5841261099250cd5604`.

What was kept: the TanStack Start + Vite + Tailwind CSS v4 project setup, the router setup, the file-route layout pattern, and the Biome configuration (moved to the repository root). What was removed: every demo page, chart, mock dataset, demo user, logo, name, and sample copy, the theme presets and font registry, the devtools, and the Nitro server. The template's UI primitives use the `base-nova` style (Base UI); Veytor keeps `components.json` on `new-york`, so the primitives were added fresh through the `shadcn` CLI. `e2e/fixtures/legacy-strings.ts` lists the template strings that must never appear.
