# Third-Party Licenses

Veytor incorporates or adapts open-source components licensed under permissive terms:

- **arhamkhnz/tanstack-shadcn-admin-dashboard** — MIT License (https://github.com/arhamkhnz/tanstack-shadcn-admin-dashboard). The frontend project setup is adapted from commit `868b59e5bab6beec29c7a5841261099250cd5604`. Copyright (c) 2026 Mohammed Arham Khan.
- **shadcn/ui** — MIT License (https://github.com/shadcn-ui/ui)
- **TanStack (Router, Query, Table)** — MIT License (https://github.com/TanStack)
- **Axum / Tokio / SQLx / Underway** — MIT / Apache-2.0 Licenses
- **jsonschema** — MIT; **unicode-normalization** — MIT OR Apache-2.0; **jiff** — Unlicense OR MIT (LLM gateway)
- **reqwest** (rustls with native root certificates) — MIT OR Apache-2.0 (LLM provider adapters)

## Frontend dependencies (`frontend/package.json`)

Runtime (shipped in the browser bundle):

- **React, React DOM** — MIT
- **TanStack Router, TanStack Start, TanStack Query (`@tanstack/react-query`, `@tanstack/query-core`)** — MIT
- **TanStack Table (`@tanstack/react-table`, `@tanstack/table-core`)** — MIT
- **react-hook-form, @hookform/resolvers** (with its dependency `@standard-schema/utils`) — MIT
- **zod** — MIT
- **Radix UI (`radix-ui`)** — MIT
- **cmdk** (command palette) — MIT
- **openapi-fetch** (typed API client, with its dependency `openapi-typescript-helpers`) — MIT
- **i18next, react-i18next** — MIT
- **lucide-react** — ISC
- **class-variance-authority** — Apache-2.0
- **clsx, tailwind-merge** — MIT
- **Bricolage Grotesque, Hanken Grotesk, JetBrains Mono** (`@fontsource-variable/*` and `@fontsource/*`, self-hosted) — SIL Open Font License 1.1

Build and test tooling (not shipped):

- **Vite, @vitejs/plugin-react, Tailwind CSS, @tailwindcss/vite, tw-animate-css, Vitest** — MIT
- **TypeScript, Playwright** — Apache-2.0
- **Biome** — MIT OR Apache-2.0
- **oidc-provider** (the local test identity provider of the single sign-on E2E scenarios, loopback only) — MIT. Its dependencies (`koa`, `jose`, and others) are MIT.
- **openapi-typescript** (API type generator) — MIT. Its dependencies (`@redocly/openapi-core` and others) are MIT, ISC, Apache-2.0 (`yaml-ast-parser`), or MIT OR CC0-1.0 (`type-fest`).
- **lightningcss** (transitive, CSS compiler used by Tailwind CSS v4 at build time) — MPL-2.0; not shipped and not modified.
- **caniuse-lite** (transitive, browser support data) — CC-BY-4.0
