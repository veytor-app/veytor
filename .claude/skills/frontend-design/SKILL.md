---
name: frontend-design
description: Enforces Veytor's visual identity (The Overlap) and React + TanStack + shadcn/ui engineering standards whenever creating or editing UI components, pages, or styles.
---

# Veytor Frontend Design Skill

Use this skill automatically whenever you create, refactor, or review any file under `frontend/` or any user-facing UI component.

## Mandatory References
Before writing UI code, ensure alignment with:
1. `docs/design/BRAND_GUIDELINES.md`
2. `docs/design/FRONTEND_GUIDELINES.md`
3. `frontend/src/styles/tokens.css`

## Execution Checklist (Run on Every UI Task)
0. **Start from the page recipes** in `docs/design/FRONTEND_GUIDELINES.md` §3: page header, loading, error, empty state, list, form, dialog, sheet, menu item.
1. **Use `shadcn/ui` primitives first:** Install missing primitives with `pnpm dlx shadcn@latest add <component>` (`new-york` style, `lucide-react` icons). Never hand-code accessible dialogs, dropdowns, sheets, or tables from scratch.
2. **Use the design tokens:**
   - Use ONLY semantic Tailwind classes (`bg-background`, `bg-card`, `text-foreground`, `text-muted-foreground`, `border-border`, `text-signal-foreground`, `bg-ember-subtle`).
   - Zero hardcoded colors in TSX, zero gradients on surfaces, zero glassmorphism, zero emojis or sparkles as icons.
   - A card is `bg-card shadow-card rounded-xl border`; controls are `rounded-md`; statuses are pills. Only the shadows `shadow-control`, `shadow-card`, and `shadow-overlay` exist.
   - Use `font-display` for headings and large numbers, `font-sans` for everything else with `tabular-nums` for numbers, and `font-mono` only for code, keys, and hashes.
   - Put `PersonAvatar` next to a person's name and take stage colors from `stageTones`.
3. **Wire TanStack cleanly:**
   - Server data via `@tanstack/react-query` hooks (never `useEffect` + `fetch`).
   - Filters/pagination/sort state synced to URL search params via `@tanstack/react-router`.
   - Candidate lists and audit logs built on `@tanstack/react-table`.
4. **Global-First i18n:** Put every user-visible string in `en-US` and `pt-BR` translation files via `t(...)`.
5. **E2E Verification Readiness:**
   - Add deterministic `data-testid` attributes on key controls.
   - Verify BOTH Light and Dark mode legibility (≥ 4.5:1 body, ≥ 7:1 primary headings) and `en-US` / `pt-BR` rendering during `/verify` Playwright runs.
