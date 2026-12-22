---
name: frontend-design
description: Enforces Veytor's Option 2 Nordic Precision visual identity and React + TanStack + shadcn/ui engineering standards whenever creating or editing UI components, pages, or styles.
---

# Veytor Frontend Design Skill

Use this skill automatically whenever you create, refactor, or review any file under `frontend/` or any user-facing UI component.

## Mandatory References
Before writing UI code, ensure alignment with:
1. `docs/design/BRAND_GUIDELINES.md`
2. `docs/design/FRONTEND_GUIDELINES.md`
3. `frontend/src/styles/tokens.css`

## Execution Checklist (Run on Every UI Task)
1. **Use `shadcn/ui` primitives first:** Install missing primitives with `pnpm dlx shadcn@latest add <component>` (`new-york` style, `lucide-react` icons). Never hand-code accessible dialogs, dropdowns, sheets, or tables from scratch.
2. **Enforce Nordic Precision tokens:**
   - Use ONLY semantic Tailwind classes (`bg-background`, `bg-card`, `text-foreground`, `text-muted-foreground`, `border-border`, `text-signal`, `bg-signal-subtle`, `bg-warning-subtle`).
   - Zero hardcoded hex colors in TSX.
   - Zero purple/neon AI gradients, zero glassmorphism, zero heavy drop shadows, zero emojis as UI icons.
   - Use `1px` crisp borders (`border`) and `6px` radius (`rounded-md`).
   - Use `font-display` (`Space Grotesk`) for headings, `font-sans` (`Inter`) for UI body, and `font-mono tabular-nums` (`JetBrains Mono`) for scores, dates, counts, and audit IDs.
3. **Wire TanStack cleanly:**
   - Server data via `@tanstack/react-query` hooks (never `useEffect` + `fetch`).
   - Filters/pagination/sort state synced to URL search params via `@tanstack/react-router`.
   - Candidate lists and audit logs built on `@tanstack/react-table`.
4. **Global-First i18n:** Put every user-visible string in `en-US` and `pt-BR` translation files via `t(...)`.
5. **E2E Verification Readiness:**
   - Add deterministic `data-testid` attributes on key controls.
   - Verify BOTH Light and Dark mode legibility (≥ 4.5:1 body, ≥ 7:1 primary headings) and `en-US` / `pt-BR` rendering during `/verify` Playwright runs.
