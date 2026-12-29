# Third-Party Licenses

Veytor incorporates or adapts open-source components licensed under permissive terms:

- **arhamkhnz/tanstack-shadcn-admin-dashboard** — MIT License (https://github.com/arhamkhnz/tanstack-shadcn-admin-dashboard). The frontend project setup is adapted from commit `868b59e5bab6beec29c7a5841261099250cd5604`. Copyright (c) 2026 Mohammed Arham Khan.
- **shadcn/ui** — MIT License (https://github.com/shadcn-ui/ui)
- **TanStack (Router, Query, Table)** — MIT License (https://github.com/TanStack)
- **Axum / Tokio / SQLx / Underway** — MIT / Apache-2.0 Licenses
- **jsonschema** — MIT; **unicode-normalization** — MIT OR Apache-2.0; **jiff** — Unlicense OR MIT (LLM gateway); **jiff-tzdb** — Unlicense OR MIT (scheduling time zones)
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

## Data

- **Unicode CLDR 49.1 subdivision names** — Unicode-3.0 (https://github.com/unicode-org/cldr/tree/release-49-1/common/subdivisions). The English and Portuguese names in `frontend/src/locales/subdivision-names/`, shipped in the browser bundle. Copyright © 1991-2026 Unicode, Inc. (the data files); the notice below is the one in the `LICENSE` of that release.

- **Unicode CLDR 48.0 English territory names** — Unicode-3.0 (https://github.com/unicode-org/cldr/tree/release-48). The country names in `crates/ats-core/src/country_packs/country_names.en-US.tsv`, compiled into the server binary. Copyright © Unicode, Inc.; the license below applies.

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 2001–2026 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.

SPDX-License-Identifier: Unicode-3.0
```
