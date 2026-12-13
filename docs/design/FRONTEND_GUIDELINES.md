# Veytor Frontend Engineering Guidelines (React + TanStack + shadcn/ui)

> **Audience:** Human engineers and autonomous coding agents. Every UI PR MUST adhere to these standards and pass `/verify`.

## 1. Canonical Frontend Stack
- **Runtime & Package Manager:** Node.js 24 + `pnpm`
- **Core UI:** React 19 + TypeScript (`strict: true`, no `any`) + Vite
- **Routing:** `@tanstack/react-router` (file-based type-safe routes + search param validation via Zod)
- **Server State:** `@tanstack/react-query` (single source of truth for API caching, invalidation, optimistic updates — never duplicate server state in Zustand/Redux)
- **Data Tables:** `@tanstack/react-table` wrapped in `shadcn/ui` `DataTable`
- **Styling & Primitives:** Tailwind CSS v4 (`src/styles/tokens.css`) + **`shadcn/ui` (`new-york` style)** + `lucide-react` icons
- **Forms & Validation:** `react-hook-form` + `zod`
- **i18n (Global-First):** `i18next` / `react-i18next` with `en-US` as default fallback and modular locale bundles (`pt-BR`, `es-ES`, `de-DE`, etc.)

## 2. Layout & Surface Discipline (Nordic Precision)
- **Theme Support:** Full **Dark Mode** (`.dark`, default on marketing/dev portal) and **Light Mode** (`:root`, selectable by recruiter preference in ATS app). NEVER hardcode hex colors in JSX (`bg-[#...]`, `text-white`); ALWAYS use semantic Tailwind tokens (`bg-background`, `text-foreground`, `bg-card`, `border-border`, `text-muted-foreground`, `text-signal`).
- **1px Structural Borders over Shadows:** Separate panels, sidebars, table headers, and cards with crisp `border` (`1px solid var(--border)`) and generous whitespace rather than heavy elevation shadows.
- **Radius Discipline:** Keep `--radius: 0.375rem` (`6px`) across buttons, inputs, cards, and badges. Avoid overly bubbly pill buttons (`rounded-full`) except on status dots or compact filter chips.
- **App Shell Geometry:**
  - Left `shadcn/ui` collapsible `Sidebar` (`240px` expanded, `56px` collapsed) with `Veytor` mark + workspace/country-pack selector.
  - Sticky `52px` top header bar with breadcrumb, global `Cmd+K` Command Palette (`shadcn/ui Command`), theme toggle, and locale switcher (`en-US` / `pt-BR`).
  - Dense main workspace (`max-w-[1440px]`, `p-6`) optimized for keyboard-driven recruiting workflows.

## 3. Core Veytor ATS UI Patterns

### A. Candidate Pipeline Table (`@tanstack/react-table` + `shadcn/ui`)
- Columns MUST use `font-mono tabular-nums` for Match Score (`4.5 / 5.0`), applied date, and stage duration.
- Support sticky header, column sorting, multi-select bulk actions bar, URL-synced filters (via TanStack Router `validateSearch`), and row virtualization (`@tanstack/react-virtual`) for pipelines > 200 rows.
- Never truncate candidate names without a tooltip; keep row height compact (`44px–48px`).

### B. Explainable Match Score & Clickable Citations (`ATS-018` / `ATS-019`)
- Display numeric score (`0.0–5.0` in `0.5` steps) alongside a clean horizontal micro-bar in `bg-signal` (never rainbow gauges).
- Split criteria clearly into **Skill Relevance** and **Experience Relevance** using `shadcn/ui Tabs` or `Accordion`.
- Every evidence badge (`Resume · p.2`, `Interview · 04:12`) MUST be an interactive button that scrolls and highlights the exact span in the side-by-side document/transcript drawer (`shadcn/ui Sheet`).

### C. Consent-First & Integrity Signals (`ATS-017` / `ATS-021`)
- Show explicit consent status badge (`Consent: Active` in `bg-signal-subtle text-signal-foreground` vs. `Consent: Pending` in `bg-warning-subtle text-warning`).
- **Hard Product Rule:** Integrity/fraud signals (`PDF metadata`, `Cross-stage mismatch`) MUST render as neutral/amber review callouts with a mandatory human review action (`Mark Reviewed` / `Dismiss with Note`). NEVER render an "Auto-Reject" button.

### D. Country Compliance Pack Indicators
- Display active jurisdiction cleanly using subtle outlined badges (`US · FCRA`, `EU · GDPR`, `BR · LGPD`) with `font-mono text-xs` — no giant cartoon flags.

## 4. Accessibility, i18n & Verification Contract
- **No hardcoded user-facing strings:** Every label, button, toast, and empty state MUST go through `t('namespace.key')` with complete entries in `locales/en-US.json` and `locales/pt-BR.json`.
- **Keyboard First:** All dialogs, sheets, dropdowns, and command menus MUST work via keyboard (`Tab`, `Esc`, `Enter`, `Cmd+K`) using `shadcn/ui` Radix primitives.
- **Testability (`data-testid`):** Add stable `data-testid` attributes to critical interactive controls (e.g., `data-testid="candidate-row-{id}"`, `data-testid="evidence-citation-{id}"`, `data-testid="consent-status-badge"`, `data-testid="locale-switcher"`) so Playwright E2E verification never relies on brittle CSS selectors or `waitForTimeout`.
- **Component Installation Rule:** Always add base primitives via `pnpm dlx shadcn@latest add <component>` into `src/components/ui/`; never hand-roll accessible modals, popovers, selects, or command palettes from scratch.
