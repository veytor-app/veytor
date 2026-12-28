# ADR 0001: The frontend is a static SPA built with TanStack Start

- **Status:** Accepted. Replaced for `/careers/*` by [ADR 0025](0025-server-html-for-public-careers-pages.md).
- **Date:** 2026-11-29
- **Spec:** `docs/specs/frontend-bootstrap.md` (sections 2.3 and 12)

## Context

The recruiter app in `frontend/` is bootstrapped from a TanStack Start template. TanStack Start can run as a full-stack framework with a Node.js server (server-side rendering, server functions) or in SPA mode, where the build prerenders one HTML shell and the browser renders every route.

Veytor's backend is the Rust API (`Axum`). Every piece of server logic, authorization, and tenant isolation lives there. A second server runtime for the UI would add a deployment unit, a second place for auth and data access, and a Node.js process to patch and monitor, for no product need: the app sits behind sign-in, so search-engine rendering does not apply.

## Decision

TanStack Start runs in **SPA/static mode** (`spa.enabled` in `frontend/vite.config.ts`).

- `pnpm --dir frontend build` emits static files only (HTML, JS, CSS, fonts, brand assets) in `frontend/dist/client/`. The prerendered shell is `index.html`.
- Any static file server or CDN can serve that directory, provided unknown paths fall back to `index.html`. The Axum API can serve it too (a later backend ticket).
- **No Node.js server runs in production.** The `dist/server/` output is a build-time artifact used only to prerender the shell; it is never deployed.
- The frontend uses no TanStack Start server functions, server routes, or request middleware. Data comes from the Rust API through the typed API client and React Query.
- The E2E suite runs against `frontend/dist/client/` served by a plain static server with an SPA fallback (`frontend/e2e/static-server.ts`), so CI proves the deployment model, not a dev server.

## Consequences

- One production runtime (Rust) and one deployment artifact for the UI (a directory of static files). Hosting is cheap and cacheable; hashed assets can be cached forever and `index.html` with `no-cache`.
- The first paint shows the empty shell until the bundle loads. A small inline script in `<head>` applies the stored theme and locale before that first paint, so there is no theme flash.
- Unknown paths are resolved by the client router (a catch-all route renders the not-found page). A static host returns HTTP 200 with the shell for them.
- Adding server rendering later would need a new ADR that supersedes this one.

## Alternatives considered

- **TanStack Start with SSR on a Node.js server.** Rejected: a second server runtime with no product need, and a second place where auth and data access could drift from the Rust API.
- **Plain Vite with TanStack Router (no Start).** Viable, but the template is built on Start, and Start's SPA mode keeps its file routing, head management, and prerendered shell with no production server.
