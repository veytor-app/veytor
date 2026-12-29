# Spec: Frontend Bootstrap (FE-001)

- **Status:** Approved. Rendering mode, auth scope, and pipeline/interviews depth are settled (section 12).
- **Edition:** Community Edition (`AGPL-3.0`), `frontend/` only. Nothing here imports from or depends on `crates/ats-ee`.
- **Owners:** Product (spec), Engineering (execution).
- **References:** `docs/design/BRAND_GUIDELINES.md`, `docs/design/FRONTEND_GUIDELINES.md`, `.claude/skills/frontend-design/SKILL.md`, `frontend/src/styles/tokens.css`, `frontend/components.json`, `assets/brand/`, `FEATURE_MAP.md`, `REVIEW.md`, `RELIABILITY_CHECKLIST.yaml`, `.claude/skills/verify/SKILL.md`, `THIRD_PARTY_LICENSES.md`.

## 1. Problem and outcome

`frontend/` contains only `tokens.css` and `components.json`. Every later ATS epic needs a working, branded, translated, themed app shell to build on. FE-001 delivers that shell, with no product features and no demo data.

When FE-001 is done, a recruiter-facing SPA:

- builds to static files with `pnpm --dir frontend build`;
- shows the Veytor app shell on every ATS route;
- switches between `en-US` and `pt-BR` and between Light and Dark with no reload;
- has a typed API client and a React Query provider ready for ATS-001 and later epics;
- passes the frontend part of the verification gate, including Playwright E2E in both locales and both themes.

## 2. Scope

1. **Template import.** Bootstrap `frontend/` from the MIT-licensed `arhamkhnz/tanstack-shadcn-admin-dashboard` (TanStack Start, Vite, React 19, Tailwind CSS v4, `shadcn/ui` `new-york`, Biome). Record the upstream commit SHA in `frontend/README.md`.
2. **Pruning.** Remove every demo module, page, chart, mock dataset, demo user, template logo, template name, and template sample copy that the route map in section 4 does not use. Remove any analytics, telemetry, or third-party runtime calls.
3. **Rendering mode.** TanStack Start in SPA/static mode. The build output is static files (HTML, JS, CSS, assets) that any static file server or CDN can serve with a fallback to the SPA shell. No Node.js server runs in production. Record this as `docs/adr/0001-frontend-spa-static-rendering.md`.
4. **Theming.** Light and Dark mode driven only by `frontend/src/styles/tokens.css` (section 7).
5. **Brand.** Veytor mark, wordmark, favicons, and OG image from `assets/brand/`; self-hosted fonts and the visual identity of `docs/design/BRAND_GUIDELINES.md`.
6. **App shell.** Collapsible sidebar, sticky header with breadcrumb, theme toggle, locale switcher, and a `Cmd+K` / `Ctrl+K` navigation command palette.
7. **Route map.** All routes in section 4 as shells with i18n headings and empty states.
8. **i18n.** `i18next` / `react-i18next`, `en-US` default and fallback, complete `pt-BR` bundle (section 6).
9. **API layer.** Typed `frontend/src/lib/api-client.ts` and a `@tanstack/react-query` `QueryClientProvider` targeting `VITE_API_BASE_URL` (section 8).
10. **CI contract.** `frontend/package.json` declares `packageManager` set to the host pnpm version (`pnpm@12.21.0` as of 2026-11-29) and `engines.node` `>=24`, plus `typecheck`, `lint`, `build`, `test`, and `e2e` scripts. `pnpm-lock.yaml` is committed. CI (Node 24) runs `install --frozen-lockfile`, `typecheck`, `test`, and `build`.
11. **Docs.** Update `docs/design/FRONTEND_GUIDELINES.md` §1 from "Node.js 22 LTS" to "Node.js 24" to match CI. Add the FE-001 terms to `GLOSSARY.md` (section 11). Add the FE-001 rows to `FEATURE_MAP.md`.

## 3. Out of scope

- **Real authentication, sessions, tenants, RBAC.** `/auth/*` routes are UI shells. Real auth comes with ATS-001. No route guards in FE-001; every route is reachable without signing in.
- **Functional Kanban and calendar.** `/pipeline` and `/interviews` are route shells with layout, header, and an empty state. Drag-and-drop pipeline comes with ATS-004; scheduling comes later.
- Any demo or mock data in the UI, including KPI cards, charts, sample candidates, and sample jobs.
- The sidebar workspace and Country Compliance Pack selector, and the header user menu. These need tenants (ATS-001) and Country Compliance Packs. FE-001 shows the Veytor mark in their place.
- Backend endpoints. FE-001 makes no request to the API at runtime (section 8).
- Locales other than `en-US` and `pt-BR`. The setup supports adding more bundles without code changes beyond registering the locale.
- Marketing site, career site, and developer portal.
- Serving the static build from the Rust API (a later backend ticket).

## 4. Route map

All routes except `/auth/*` render inside the app shell (sidebar and header). `/auth/*` routes render in a minimal auth layout: Veytor wordmark, centered card, theme toggle, and locale switcher, with no sidebar.

| Path | Sidebar group | Page heading key | Content in FE-001 | Root `data-testid` |
| :--- | :--- | :--- | :--- | :--- |
| `/` | Workspace | `nav.overview` | Welcome empty state | `page-overview` |
| `/jobs` | Workspace | `nav.jobs` | Empty state | `page-jobs` |
| `/candidates` | Workspace | `nav.candidates` | Empty state | `page-candidates` |
| `/pipeline` | Workspace | `nav.pipeline` | Empty state (Kanban arrives in ATS-004) | `page-pipeline` |
| `/interviews` | Workspace | `nav.interviews` | Empty state (calendar arrives later) | `page-interviews` |
| `/settings` | — | — | Redirects to `/settings/team` | — |
| `/settings/team` | Settings | `nav.settingsTeam` | Settings sub-nav plus empty state | `page-settings-team` |
| `/settings/roles` | Settings | `nav.settingsRoles` | Settings sub-nav plus empty state | `page-settings-roles` |
| `/auth/sign-in` | — (auth layout) | `auth.signIn.title` | Email and password form shell | `page-auth-sign-in` |
| `/auth/sign-up` | — (auth layout) | `auth.signUp.title` | Name, email, password form shell | `page-auth-sign-up` |
| `/auth/forgot-password` | — (auth layout) | `auth.forgotPassword.title` | Email form shell | `page-auth-forgot-password` |
| any other path | — | `errors.notFound.title` | Not-found page with a link to `/` | `page-not-found` |

Common `data-testid` values: `app-sidebar`, `sidebar-toggle`, `nav-<route-key>` (for example `nav-jobs`, `nav-settings-team`), `breadcrumb`, `theme-toggle`, `locale-switcher`, `command-palette`, `empty-state`.

## 5. Acceptance criteria

Each criterion is checked by Playwright unless it says otherwise. "Every route" means every row of section 4, including the not-found page. Each E2E scenario runs in four combinations: `en-US` Light, `en-US` Dark, `pt-BR` Light, `pt-BR` Dark.

### 5.1 Global (every route)

- **AC-G1.** The page renders with zero browser console errors and zero uncaught page errors (`console` type `error` and `pageerror` events are collected and asserted empty).
- **AC-G2.** Zero legacy template strings. The visible text, `<title>`, and `<meta>` content contain none of the entries in `frontend/e2e/fixtures/legacy-strings.ts`. The implementer builds that list from the template at the imported commit; it contains at least the template's product name, its author name and handle, every demo person name and email, and every demo company name. A unit test also asserts that no file under `frontend/src/` contains any entry.
- **AC-G3.** Zero raw i18n keys visible: no visible text node matches a dotted key pattern (for example `nav.jobs`).
- **AC-G4.** In `pt-BR`, every visible string comes from `pt-BR.json`. No `en-US` fallback text appears where a `pt-BR` key exists (section 6).
- **AC-G5.** The browser makes no request to any origin other than the app's own origin (no font CDNs, analytics, or image hosts).
- **AC-G6.** No request is made to `VITE_API_BASE_URL` on any FE-001 route.
- **AC-G7.** An automated color-contrast audit reports no violations in Light or Dark mode (WCAG 2.1 AA: 4.5:1 for body text, 3:1 for large text and UI components).
- **AC-G8.** `document.title` is `<page heading> · Veytor` in the active locale, and `<html lang>` equals the active locale.
- **AC-G9.** No component uses hardcoded colors. Checked by a unit or lint test that fails on hex, `rgb(`, `hsl(` values, or raw palette classes such as `text-white` or `bg-zinc-900` in `frontend/src/**/*.tsx`.

### 5.2 App shell

- **AC-S1.** The sidebar shows the Veytor mark (`veytor-mark-light.svg` in both themes, because the frame is cobalt) and links to every Workspace route plus Settings. The link for the current route is marked active (`aria-current="page"`).
- **AC-S2.** Clicking `sidebar-toggle` collapses the sidebar to 88 px and expands it to 264 px. The state persists across reloads.
- **AC-S3.** The header is 80 px high and sticky, and shows a breadcrumb for the current route in the active locale.
- **AC-S4.** `Cmd+K` (macOS) or `Ctrl+K` (others) opens `command-palette`. Typing part of a route name in the active locale filters the list; `Enter` navigates to it; `Esc` closes the palette and returns focus to the element that had it.
- **AC-S5.** Every sidebar link, the theme toggle, the locale switcher, and the command palette work with the keyboard only (`Tab`, `Enter`, `Esc`, arrow keys), with a visible focus ring in `--ring` (white on the cobalt frame).
- **AC-S6.** The favicon is `assets/brand/favicon.svg` (with the PNG fallbacks), and the OG image meta tag points to `og-image-1200x630.png`.

### 5.3 Workspace and settings routes

- **AC-R1.** Navigating to each Workspace route by sidebar link and by direct URL load (deep link on the static build) renders its root `data-testid`, its page heading in the active locale, and one `empty-state` with an icon, a title, and a one-line description from the locale bundle.
- **AC-R2.** No route renders demo data, charts, or placeholder numbers.
- **AC-R3.** `/settings` redirects to `/settings/team`. Both settings pages show a settings sub-nav with Team and Roles, and the current item is active.
- **AC-R4.** `/pipeline` and `/interviews` empty states say in plain words that the feature is coming, with no date and no promise copy (keys `pipeline.empty.*`, `interviews.empty.*`).
- **AC-R5.** An unknown path renders `page-not-found` with a link back to `/` that works.

### 5.4 Auth shells

- **AC-A1.** Each `/auth/*` route renders in the auth layout (no `app-sidebar`), with the wordmark, `theme-toggle`, and `locale-switcher`.
- **AC-A2.** Forms use `react-hook-form` and `zod`. Submitting with empty or invalid fields shows field-level errors from the locale bundle, linked by `aria-describedby`.
- **AC-A3.** Submitting a valid form makes no network request and shows a neutral notice (`auth.notAvailable`) that sign-in is not available yet.
- **AC-A4.** Sign-in links to sign-up and forgot password; the other two pages link back to sign-in.
- **AC-A5.** Password fields use `type="password"` and correct `autocomplete` values (`current-password`, `new-password`, `email`).

### 5.5 Build and CI

- **AC-B1.** `pnpm --dir frontend install --frozen-lockfile`, `typecheck`, `test`, and `build` pass on Node 24 with the pinned pnpm. `npx @biomejs/biome check` passes from the repository root with zero warnings.
- **AC-B2.** The build output is static files only. Serving the output directory with a plain static server that falls back to the SPA shell renders every route by direct URL.
- **AC-B3.** TypeScript runs with `strict: true`. The codebase has no `any` and no `@ts-ignore`.
- **AC-B4.** Every new dependency has a permissive license (MIT, Apache-2.0, BSD, ISC; SIL OFL-1.1 for fonts) and is listed in `THIRD_PARTY_LICENSES.md`. A copyleft or source-available dependency is not added; escalate if no permissive option exists.
- **AC-B5.** Playwright runs headless Chromium against the built app (`vite preview` or an equivalent static server), records video, and uses only event-, condition-, or response-based waits. No `sleep`, `waitForTimeout`, or skipped tests.

## 6. i18n rules

1. Libraries: `i18next` and `react-i18next`. Bundles live in `frontend/src/locales/en-US.json` and `frontend/src/locales/pt-BR.json`. They are the only files in `frontend/` that may contain non-English text.
2. `en-US` is the default and the fallback. FE-001 does not detect the browser language: a first visit always shows `en-US`. Exception: with no chosen locale, the public job page, the application form and the talent pool form, with their receipts and their loading and error states, open in the language of the content (the job's `language`; on the talent pool form, the career site's `language`): page texts, `<html lang>`, `document.title`, the notices requested and the `locale` sent. A form is requested only once that language is known. The content's language is never stored. A choice in the locale switcher always wins, also when it equals the app's current language, and when `localStorage` is blocked it holds for that page load.
3. The locale switcher (`data-testid="locale-switcher"`) lists each locale by its own name in that language (its endonym, for example "English (US)" for `en-US`), taken from the locale bundles. Switching updates all text, `<html lang>`, and `document.title` without a reload. The choice persists in `localStorage` and is applied before first render.
4. Every user-visible string goes through `t('namespace.key')`, including `aria-label`, `title`, placeholders, validation messages, and the command palette. Keys are namespaced by area: `common`, `nav`, `shell`, `<route>`, `auth`, `errors`, `locale`, `theme`.
5. Key parity: `en-US.json` and `pt-BR.json` have exactly the same key set. A unit test fails on any missing or extra key.
6. Real translations: a `pt-BR` value differs from its `en-US` value, except for entries in a short, committed allowlist (brand and product terms such as `Veytor`, `Kanban`). A unit test enforces this.
7. A missing key at runtime logs `console.error`, so AC-G1 catches it in E2E.
8. Dates, numbers, and lists use `Intl` with the active locale. No hand-built formats.
9. Brand and code names are never translated: `Veytor` and Country Compliance Pack codes (`US · FCRA`, `EU · GDPR`, `BR · LGPD`).

## 7. Theming rules

1. `frontend/src/styles/tokens.css` and `frontend/components.json` are the source of truth. The template's theme (colors, fonts, radius, shadows) is replaced by these tokens, never the other way round. If a token is missing, add it to `tokens.css` for both `:root` and `.dark` and call it out in the PR.
2. Light is `:root`; Dark is the `.dark` class on `<html>`.
3. First visit: the theme follows `prefers-color-scheme`. `theme-toggle` switches between Light and Dark, the choice persists in `localStorage`, and it is applied before first paint (no flash of the wrong theme on reload).
4. Components use semantic Tailwind tokens only (`bg-background`, `bg-card`, `text-foreground`, `text-muted-foreground`, `border-border`, `text-signal`, and so on). No hex colors, no raw palette classes.
5. Surfaces, radius, shadows, and type follow `docs/design/BRAND_GUIDELINES.md` sections 4 and 5: only the three shadow tokens, `font-display` for headings, `font-sans` for UI, `tabular-nums` for numbers.
6. Banned (hard reject, `BRAND_GUIDELINES.md` §7): purple, violet, or indigo gradients; neon glows; glassmorphism and `backdrop-blur`; `shadow-xl` or `shadow-2xl` on cards; emojis as icons; sparkle icons. Icons are `lucide-react` at 16 or 18 px with `strokeWidth={1.75}`.
7. Signal Jade (`--signal`) is reserved for verified facts: active consent, a high match, a hire. The active nav item has the page's colour, and focus rings use `--ring`.
8. Logos are used as shipped in `assets/brand/`: never redrawn, recolored, or given effects.
9. Fonts are self-hosted (for example through `@fontsource` packages, SIL OFL-1.1). No font CDN, so no visitor data goes to a third party (AC-G5).

## 8. API client rules

1. `frontend/src/lib/api-client.ts` exports a typed client: `get`, `post`, `put`, `patch`, and `delete` with a generic response type, JSON request and response bodies, and an `AbortSignal` option.
2. The base URL is `import.meta.env.VITE_API_BASE_URL`. When it is unset, the client uses the app's own origin. `frontend/.env.example` documents the variable. `VITE_API_BASE_URL` is typed in `vite-env.d.ts`.
3. Non-2xx responses with `application/problem+json` (RFC 7807, the API's error format) are thrown as a typed `ApiError` that carries `status`, `type`, `title`, `detail`, and `instance`. Other non-2xx responses and network failures also become `ApiError` with a generic `type`.
4. The client never logs request or response bodies, tokens, or personal data.
5. `QueryClientProvider` wraps the app root with documented defaults (retry and stale time). React Query is the only server-state store; no `useEffect` plus `fetch`.
6. Because the API has no endpoints yet, FE-001 proves the client with unit tests (`pnpm --dir frontend test`) that mock `fetch`: base URL joining with and without a trailing slash, JSON parsing, Problem Details mapping, non-JSON error mapping, network failure, and abort. AC-G6 proves no route calls the API at runtime.

## 9. Verification gate

A slice is ready for review only when the repository's verification gate passes on its committed `HEAD`:

1. Frontend: `pnpm --dir frontend typecheck`, `npx @biomejs/biome check`, `pnpm --dir frontend build`, and `pnpm --dir frontend test`, all with zero warnings.
2. Rust checks from the gate still pass (FE-001 changes no Rust code).
3. Playwright E2E for the slice's `FEATURE_MAP.md` scenarios, headless Chromium, video on, in `en-US` and `pt-BR` and in Light and Dark, asserting AC-G1 to AC-G8 on every route the slice touches.
4. A proof manifest for the `HEAD` commit, with `locale_checks` and `theme_checks` true.
5. The PR states the verified commit SHA and the checks that passed, and links the recorded videos and key screenshots (each route in each theme, at least one in `pt-BR`).

## 10. Delivery slices

Each slice is a vertical, demoable change that passes the gate on its own.

1. **Slice 1 — Branded app shell.** Template import and pruning, SPA/static build, tokens and fonts, brand assets, CI contract (`packageManager`, `engines`, scripts, lockfile), Biome, Vitest and Playwright setup, app shell (sidebar, header, breadcrumb), theme toggle, locale switcher with `en-US` and `pt-BR`, Overview `/`, not-found page, ADR 0001, the Node 24 guideline fix, and the `GLOSSARY.md` terms. Covers section 2 items 1–6 and 8, section 5.1, 5.2 (except AC-S4), AC-R5, and 5.5. This first PR also commits this spec.
2. **Slice 2 — ATS workspace and settings routes.** All Workspace and Settings routes with sidebar links, breadcrumbs, settings sub-nav, empty states, and the `Cmd+K` command palette. Covers AC-S4 and 5.3. Depends on slice 1.
3. **Slice 3 — Auth shells and API layer.** The auth layout, the three `/auth/*` form shells, `api-client.ts` with unit tests, and the `QueryClientProvider`. Covers 5.4 and section 8. Depends on slice 1; can run in parallel with slice 2.

## 11. Glossary additions

- **App shell:** the persistent frame around every signed-in page: sidebar, header, breadcrumb, theme toggle, locale switcher, and command palette.
- **Route shell:** a route that renders the app shell, its page heading, and an empty state, but no feature logic yet.
- **Empty state:** the translated message a page shows when it has no data to display.
- **Locale:** a BCP 47 language tag (`en-US`, `pt-BR`) that selects the UI language bundle and `Intl` formatting. `en-US` is the default and fallback.
- **Locale bundle:** the JSON file of translated UI strings for one locale, under `frontend/src/locales/`.
- **Theme:** Light (`:root`) or Dark (`.dark`) rendering of the semantic tokens in `tokens.css`.
- **Legacy template string:** any name, logo, or copy from the upstream admin template that is not Veytor content. FE-001 allows zero.

## 12. Decisions

- **Rendering mode:** TanStack Start in SPA/static mode. `pnpm --dir frontend build` emits static assets that the Axum API or any CDN can serve. No Node.js server runs in production. Recorded in `docs/adr/0001-frontend-spa-static-rendering.md`.
- **`/auth/*` scope:** translated UI shells only (sign in, sign up, forgot password), with no backend calls. Real authentication comes with ATS-001.
- **`/pipeline` and `/interviews` depth:** route shells with the shared layout, header, and a translated empty state, with no demo data. The working Kanban comes with ATS-004.
