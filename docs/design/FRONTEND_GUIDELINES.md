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

## 2. Layout & Surface Discipline
- **Themes:** Light (`:root`) and Dark (`.dark`) are equal. NEVER hardcode colors in JSX (`bg-[#...]`, `text-white`); ALWAYS use semantic Tailwind tokens (`bg-background`, `bg-card`, `border-border`, `text-muted-foreground`, `text-signal-foreground`).
- **Surfaces:** a card is `bg-card shadow-card rounded-xl border`. Menus, dialogs, and drawers use `shadow-overlay`, from their primitive. `shadow-control` is for buttons and fields. No other shadow exists.
- **Radius:** `rounded-md` for controls, `rounded-lg` for menus and board cards, `rounded-xl` for cards, `rounded-2xl` for dialogs and large panels. Pills (`rounded-full`) are for statuses and counts.
- **On ink:** a brand panel is `bg-ink` with an inner element that has the `dark` class, so its content uses the dark tokens in both themes.
- **App shell:**
  - The menu (`264px` expanded, `88px` collapsed) is part of the cobalt frame: the mark, the business unit, then the pages in the sections of `NAV_SECTIONS` (the whole picture, hiring, people) and Settings. Items are 48 px high. In a window lower than 880 px, on desktop only, items are 40 px and the menu has less space around its parts, so that every page shows at 1280 x 720. Where the list is still longer than the window, a chevron under it says so. The open one is a piece of the page (`nav-tab` in `tokens.css`).
  - The page is a rounded sheet on that frame, with a sticky `80px` header: breadcrumb, `Cmd+K` palette (pages and open jobs), locale switcher, theme toggle, account.
  - Content is at most `1440px` wide.
- **One main action per page**, in the page header, as the only filled button there. Everything else is `outline` or `ghost`.
- **Shared brand parts** (`src/components/brand/`): `PersonAvatar` next to a person's name, `OverlapGlyph` next to a match score, `OverlapArt` on brand panels. All are decorative: the name and the score are always written.
- **Stages** always take their color from `stageTones` (`src/lib/pipeline/stage-tone.ts`).

## 3. Page Recipes
Build a new page from these parts. A page that needs something else extends the shared part, so every page gets it.

| Need | Use | Rule |
| :--- | :--- | :--- |
| The top of a page | `PageHeader` (`src/components/shell/page-header.tsx`) | One title, one sentence, the actions. States go in `meta`. `compact` is only for a surface that needs the height, such as the board. |
| Loading | `QueryLoading` | A skeleton with the shape of what comes, never a spinner in an empty page. |
| An error | `QueryError` | Says what failed in plain words and has a retry. A `403` shows the no-access page by itself. |
| Nothing here yet | `EmptyState` | Says what will appear here and offers the action that starts it. |
| A list of records | `Table` inside a card | The name comes first, with `PersonAvatar` for a person. Statuses are `Badge`. The row's main link is the name. |
| A few numbers | A card per number | The label above in 15 px, the number in `font-display text-4xl`, what it means below. |
| Something waits for the user | `bg-ember-subtle text-ember-foreground` | Ember means "waits for you" and nothing else. |
| A form | Label above, field, then help or error below | Full width on a phone, at most `max-w-xl` on a wide screen. One filled button, at the end. |
| A short task on top of a page | `Dialog` | A question or up to about six fields. |
| Details without leaving the list | `Sheet` | The list stays where it was when the sheet closes. |
| Settings | A page under `/settings` in `SETTINGS_SUB_NAV` | The sub-menu stays in place; the page has its own `PageHeader`. |
| A new item in the menu | `NAV_SECTIONS` in `nav-items.ts` | Put it in the section of the work it belongs to: hiring or people. |

**Sizes.** Use the sizes of the primitives, not your own: `Button` default (44 px) in forms and page headers, `sm` (40 px) in toolbars, `xs` and `icon-xs` (32 px) inside a row or a card.

**Check it like a user.** Look at the page at 1440, 1280, 1024, 768, and 390 px wide, in both themes and in `pt-BR`, whose texts are longer. At 1280 x 720 the main content must be visible without scrolling the page.

## 4. Core Veytor ATS UI Patterns

### A. Candidate Pipeline Table (`@tanstack/react-table` + `shadcn/ui`)
- Columns MUST use `tabular-nums` for Match Score (`4.5 / 5.0`), applied date, and stage duration.
- Support sticky header, column sorting, multi-select bulk actions bar, URL-synced filters (via TanStack Router `validateSearch`), and row virtualization (`@tanstack/react-virtual`) for pipelines > 200 rows.
- Never truncate candidate names without a tooltip. A row is at least `44px` high; the `Table` primitive sets the spacing.

### B. Explainable Match Score & Clickable Citations (`ATS-018` / `ATS-019`)
- Display numeric score (`0.0–5.0` in `0.5` steps) with the overlap glyph, and each component with a horizontal micro-bar in `bg-signal` (never gauges).
- Split criteria clearly into **Skill Relevance** and **Experience Relevance** using `shadcn/ui Tabs` or `Accordion`.
- Every evidence badge (`Resume · p.2`, `Interview · 04:12`) MUST be an interactive button that scrolls and highlights the exact span in the side-by-side document/transcript drawer (`shadcn/ui Sheet`).

### C. Consent-First & Integrity Signals (`ATS-017` / `ATS-021`)
- Show explicit consent status badge (`Consent: Active` in `bg-signal-subtle text-signal-foreground` vs. `Consent: Pending` in `bg-warning-subtle text-warning`).
- **Hard Product Rule:** Integrity/fraud signals (`PDF metadata`, `Cross-stage mismatch`) MUST render as neutral/amber review callouts with a mandatory human review action (`Mark Reviewed` / `Dismiss with Note`). NEVER render an "Auto-Reject" button.

### D. Country Compliance Pack Indicators
- Display active jurisdiction cleanly using subtle outlined badges (`US · FCRA`, `EU · GDPR`, `BR · LGPD`) in `text-xs`, without flags.

## 5. Accessibility, i18n & Verification Contract
- **No hardcoded user-facing strings:** Every label, button, toast, and empty state MUST go through `t('namespace.key')` with complete entries in `locales/en-US.json` and `locales/pt-BR.json`.
- **Keyboard First:** All dialogs, sheets, dropdowns, and command menus MUST work via keyboard (`Tab`, `Esc`, `Enter`, `Cmd+K`) using `shadcn/ui` Radix primitives.
- **Testability (`data-testid`):** Add stable `data-testid` attributes to critical interactive controls (e.g., `data-testid="candidate-row-{id}"`, `data-testid="evidence-citation-{id}"`, `data-testid="consent-status-badge"`, `data-testid="locale-switcher"`) so Playwright E2E verification never relies on brittle CSS selectors or `waitForTimeout`.
- **Component Installation Rule:** Always add base primitives via `pnpm dlx shadcn@latest add <component>` into `src/components/ui/`; never hand-roll accessible modals, popovers, selects, or command palettes from scratch.
