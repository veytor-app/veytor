# Talvoro DESIGN.md — frontend visual, UX, and anti-slop operating rules

**Purpose.** One operational reference for every agent and engineer who touches Talvoro UI. It consolidates the binding identity (`docs/design/BRAND_GUIDELINES.md`), the engineering standards (`docs/design/FRONTEND_GUIDELINES.md`), the token values (`frontend/src/styles/tokens.css`), and the anti-generic-AI rules from the public skill ecosystem (Anthropic `frontend-design`, Leonxlnx `taste-skill`, Nutlope `hallmark`, Paul Bakaus `impeccable`, Damir Sokolovsky `unslop`, Molveau `anti-slop`).

**Precedence.** Identity conflicts → `BRAND_GUIDELINES.md` wins. Token values → `tokens.css` wins. Stack and component mechanics → `FRONTEND_GUIDELINES.md` wins. Everything below is how to exercise judgment inside those rails.

## 1. Design direction: Nordic Precision, operated at work speed

Talvoro is a recruiting work tool used all day by recruiters and hiring teams across jurisdictions. The product surface is **Operate/Read mode**: ambition shows as precision and restraint, not decoration. Marketing/docs surfaces are **Persuade mode** and may carry one signature moment; the app never does.

The direction in one line: **obsidian and gallery-white surfaces, 1px hairline structure, Signal Teal spent only on high-signal states (70/20/10), Space Grotesk display type, dense-but-calm data density, keyboard-first.**

Ground choices in the subject (Anthropic rule): a recruiter scanning 200 candidates needs hierarchy, stable geometry, and honest status — not a hero. Before designing any screen, write the taste contract (§11, pass 1) in the PR description.

## 2. Tokens: semantic only, values live in `tokens.css`

- Use semantic classes only: `bg-background`, `bg-card`, `bg-popover`, `text-foreground`, `text-muted-foreground`, `border-border`, `bg-primary`, `bg-signal`, `text-signal`, `bg-signal-subtle`, `bg-warning-subtle`, `bg-info-subtle`, `bg-destructive`. **Zero hardcoded hex in TSX** (`bg-[#0D9488]`, `text-white`, `bg-zinc-900` all fail review).
- Color budget **70/20/10**: ~70% neutral canvas, ~20% structural surface/border contrast, ~10% Signal Teal, reserved for verified consent, high match, focus rings, and active navigation. Amber is for pending/integrity review only. Red is destructive/error only. If a screen needs a second accent color, the design is wrong.
- Structure with `1px solid var(--border)` and whitespace. Normal cards carry **no drop shadow**; elevation is expressed by surface level (`background` → `card` → `popover`), not blur.
- Radius discipline: `--radius: 0.375rem` (6px) for buttons, inputs, cards, badges. `rounded-full` only for status dots and compact filter chips.
- Charts use `--chart-1`…`--chart-5` tokens only; never a rainbow palette, never a second hue family invented per chart.

## 3. Typography

- Display/headings: `font-display` (Space Grotesk 600/700, tracking `-0.025em`). Body/UI: `font-sans` (Inter 400/500/600), 14px in dense app views, 16px in marketing/docs. Data, scores, dates, counts, audit hashes: `font-mono tabular-nums` (JetBrains Mono).
- Type is the personality. Set an intentional scale; do not default every heading to the same size/weight stack. Marketing copy lines stay under ~80 characters; body line-height slightly generous in serif contexts (n/a in product UI).
- Hard bans (the generated-page tells): accenting a single word in a colored/italic word inside a headline; all-caps labels as decoration (exception: genuine micro-labels/badges in mono, e.g. jurisdiction badges `US · FCRA`); adding an eyebrow/kicker line above a heading that merely repeats it.

## 4. Layout and structure

- App shell geometry is fixed by `FRONTEND_GUIDELINES.md`: collapsible sidebar 240px/56px, sticky 52px header with breadcrumb, Cmd+K palette, theme and locale switchers; main workspace `max-w-[1440px]`, `p-6`.
- One primary task per screen. Equal left/right content edges. A section heading never peeks orphaned at a viewport edge on marketing pages.
- Structural devices encode information, they do not decorate: numbering (`01/02/03`) only when content really is a sequence; dividers separate groups, not fill space; badges carry state, not vibes. Remove any label a reader could delete without losing information.
- Empty states are actionable: one sentence of what this is, one primary action. Never a decorative illustration with no next step, never "No data" naked text.

## 5. Components and required states

- `shadcn/ui` (`new-york`) primitives first, installed via `pnpm dlx shadcn@latest add <component>` into `src/components/ui/`. Never hand-roll dialogs, popovers, selects, sheets, or command menus.
- Icons: `lucide-react`, 16px/18px, `strokeWidth={1.75}`. Never emojis as icons; never the generic sparkle icon next to AI features — label AI transparently (`Explainable Match`, `Skill Relevance`, `Audit Log`).
- Every interactive component covers its states: default, hover, focus-visible, active/pressed, disabled, loading, empty (where applicable), error. A component that only works in its screenshot state is unfinished.
- Data tables (`@tanstack/react-table`): sticky header, URL-synced sort/filter/pagination, compact 44–48px rows, tooltips instead of truncation, virtualization past 200 rows.
- Talvoro patterns: match-score micro-bar in `bg-signal` (never rainbow gauges) with clickable evidence citations that scroll/highlight the source span; consent badges (`bg-signal-subtle` active vs `bg-warning-subtle` pending); integrity signals render as neutral/amber review callouts with a human action — **never an Auto-Reject button**; jurisdiction badges in `font-mono text-xs`.

## 6. Motion

- Motion that answers a person's action (opening, expanding, confirming, filtering) is welcome and should show what changed. Duration 150–250ms, ease-out, transform/opacity only.
- One orchestrated entrance per page maximum. No fade-and-slide-up on every section, no hover lift on every card, no loops, carousels, tilt, or timed tab cycling. If everything moves, nothing is signal.
- `prefers-reduced-motion` disables non-essential motion. Focus must never be lost during animation.

## 7. Copy, i18n, and honesty

- Plain, direct copy in the brand voice (Linear/Stripe/PostHog register): no hype adjectives ("revolutionary", "magic", "seamless"), no exclamation spam, no filler subheadings that restate the heading.
- Every user-visible string goes through `t('namespace.key')` with complete `en-US` and `pt-BR` entries. Default locale `en-US`.
- Never fabricate metrics, testimonials, logos, or counts. Real content over placeholder content; if data does not exist yet, show the honest empty state (§4).
- Captions under visuals are banned unless they carry information (evidence citations, data labels). Credits, when legally needed, go in one footer line.

## 8. Accessibility floor (never ships below this)

Contrast ≥ 4.5:1 body text, ≥ 7:1 primary headings, in **both** themes. Visible Signal-Teal focus ring on every interactive element. Full keyboard operability (Tab/Shift-Tab/Esc/Enter/Cmd+K) via Radix primitives. Touch targets ≥ 40px in dense views. Status never conveyed by color alone (pair with text/icon). Verify in Light and Dark, `en-US` and `pt-BR`, during `/verify`.

## 9. Anti-slop rulebook (consolidated tells — hard reject in review)

Defaults every model falls into; any one present without a recorded reason fails the anti-generic pass (§11):

1. Purple/violet/indigo AI gradients, gradient text, neon glow, glowing borders/auras.
2. Glassmorphism / `backdrop-blur` floating cards over busy backgrounds.
3. Heavy blurred shadows (`shadow-xl`/`shadow-2xl`) on normal cards.
4. Cards inside cards; equal four-across stat cards with emoji icons.
5. Centered hero = big number + small label + supporting stats + gradient accent (default treatment; needs explicit justification).
6. Eyebrow/kicker labels above every heading; tracked-capital micro-labels as decoration.
7. One colored/italic word inside a headline.
8. Decorative `01/02/03` numbering on non-sequential content; decorative status dots and badges that encode no state.
9. Emoji or sparkle icons as UI decoration; icon + heading rows where the icon adds nothing.
10. Fake browser chrome, fake product screenshots, fabricated metrics/testimonials/logos.
11. Lorem ipsum or filler copy; subtitles that repeat the heading; captions explaining what is already visible.
12. Identical section rhythm repeated down the page (same layout six times); generic stock-photo hero with no product truth.
13. Sign-up/email capture bolted to the end of every page; forms that thank without submitting.
14. Hover animation on everything; entrance animations on every section.
15. Mixed icon styles, inconsistent radii/shadows that drift from tokens, hardcoded hex colors.

Talvoro-specific hard rejects already in `BRAND_GUIDELINES.md` §5 stand unchanged (items 1–5 there are a subset of the list above).

## 10. Skill routing — which skill for which job

| Job | Skill / source | Where it lives |
|---|---|---|
| Any UI change (mandatory) | Talvoro `frontend-design` | `.claude/skills/frontend-design/` (project) |
| Direction, palettes, UX patterns reference | `ui-ux-pro-max` | `~/.agents/skills/ui-ux-pro-max` |
| Compliance review (a11y/UX guidelines) | `web-design-guidelines` | `~/.agents/skills/web-design-guidelines` |
| Polish details (spacing, alignment, micro-interactions, feel) | `make-interfaces-feel-better` | `~/.agents/skills/make-interfaces-feel-better` |
| Greenfield screens needing divergent concepts | `expert-design-decomposition` | `~/.agents/skills/expert-design-decomposition` |
| Canvas mockups / visual exploration | `superdesign` | `~/.agents/skills/superdesign` |
| Anti-slop method (external reference) | Molveau `anti-slop` (merges Sokolovsky `unslop` + Leonxlnx `taste-skill`) | github.com/molveau/skills |
| Art direction reference (external) | Leonxlnx `taste-skill` v2.5 | github.com/Leonxlnx/taste-skill |
| Structural-variety reference (external) | Nutlope `hallmark` | github.com/Nutlope/hallmark |
| Design-move vocabulary + detector (external) | Paul Bakaus `impeccable` | github.com/pbakaus/impeccable |
| Direction brief (external) | Anthropic `frontend-design` | github.com/anthropics/skills |

Deliberately **not** imported wholesale: taste-skill's shader/3D/hero-moment machinery and Hallmark's fifty themes — they target marketing pages and conflict with Operate-mode restraint and the locked Nordic Precision identity. Borrow their passes and bans, not their surfaces. Note licenses: `unslop` is CC BY 4.0 (credit Damir Sokolovsky if its text is adapted); the others above are MIT/Apache-2.0.

## 11. The six passes (run in order, evidence in the PR)

1. **Taste contract.** Before coding, write in the PR: the screen's one job, its audience moment, the palette/type/layout choices in one line each, and the single signature detail. List the generic defaults you would normally pick — then avoid them (§9).
2. **Build.** Tokens only, shadcn primitives, all component states, i18n keys, `data-testid` on critical controls.
3. **Look.** Render in a real browser at 1440/1024/768/390, Light and Dark. Fix in batches between looks, not one screenshot per nit.
4. **Anti-generic pass.** Walk §9 against the rendered result. Each tell found is either removed or justified in one line in the PR ("kept because…").
5. **Polish pass.** Edge alignment, spacing rhythm, type scale, focus/hover/active details, empty/error/loading states, copy trim (delete any line that adds no information).
6. **Floor check.** §8 contrast/keyboard/reduced-motion verification in both locales and themes, as part of `/verify`.

## 12. Pattern references (Mobbin-informed)

[Mobbin](https://mobbin.com) is a library of 600,000+ real shipped screens organized by flow and pattern (onboarding, empty states, settings, search, dashboards). It requires login (free tier exists; agent access via Mobbin MCP on Pro/Team plans). Its value is evidence: how real products handle a screen, with edge cases included. Study patterns there; never copy a brand's identity. Searches worth running per Talvoro surface, and the adoption each should produce:

| Talvoro surface | Mobbin pattern to study | Adoption target |
|---|---|---|
| Overview (home) | Dashboard pattern (1,269 screens in Mobbin): Remote ("Hello, Jane Doe" + Things-to-do list + Your team / Team by country + upcoming people events), Cake Equity (stat stack + Activity column), Quicken (accounts rail + plan cards) | Replace the static welcome with Remote's shape: greeting, a needs-attention list (pending approvals, expiring consents, overdue privacy requests), and a right rail (units by country, upcoming retention/expiry events). Linear-style triage is the bar. |
| Jobs list | Filtering & Sorting flows (2,084 in Mobbin): Deel "Filtering People" (8 screens: search + filter chips + All Filters popover with Reset/Show Results + result count + Edit Columns), Stripe "Filtering payments" (9 screens) | Filter chips with popover multi-selects, live result counts, saved views, bulk status actions, column editor; keep the dense table and formatted salary ranges Talvoro already has. |
| Job editor | "form wizard", "setup checklist", "settings" (Mobbin flows) | Sectioned form with sticky save bar and a live Country Pack readiness checklist (contract type, pay transparency, guardrail) instead of errors only at the end. |
| Candidates list | Deel "Filtering People" flow (above) | Consent-state and date filters, bulk actions (export, anonymize request), saved views. Consent columns stay always visible — that is a Talvoro signature, keep it. |
| Candidate detail | "profile detail", "activity timeline" | Two-pane record: profile/consent sticky on the left, activity and evidence timeline on the right; clickable citations per §5. |
| Settings (team, units, roles, AI) | "settings team", "invite flow", "danger zone" | Already strong; add settings search, separated danger zone for archive/deactivate, and invite-by-link states Mobbin flows show. |
| Privacy portal (candidate) | "magic link", "receipts", "account deletion" | Confirmation and expiry states for the one-time link; consent history as a receipt timeline — the hash-chained ledger visualized is Talvoro's signature moment. |
| Auth | "sign in", "SSO" | SSO entry when OIDC (ATS-001 S11) ships; keep remembered-organization behavior. |

Reference apps to look at first inside Mobbin: Linear (inbox triage, command palette, keyboard density; 448 web screens, onboarding flow included), Mercury (present in the library), Remote and Deel (global-workforce dashboards and people tables — the closest analogs to Talvoro's home and candidate list). Verified 2026-12-09: Ashby and Greenhouse are **not** in the Mobbin library (text search only), so recruiting-native density has no Mobbin reference yet — Deel/Remote are the substitute. Free-tier limits observed: the first screens of an app and the top results of a pattern are viewable; deeper grids are blurred behind Pro (R$50/month); Mobbin MCP is the agent-access path on Pro/Team. Mobbin's own case notes (Cursor, OKX) describe the working method: search the pattern, shortlist three screens, steal the structure, keep your tokens.

## 13. References

- Binding: `docs/design/BRAND_GUIDELINES.md` · `docs/design/FRONTEND_GUIDELINES.md` · `frontend/src/styles/tokens.css` · `.claude/skills/frontend-design/SKILL.md`
- Anthropic, `frontend-design` skill — https://github.com/anthropics/skills/tree/main/skills/frontend-design
- Leonxlnx, `taste-skill` (design-taste-frontend) — https://github.com/Leonxlnx/taste-skill
- Nutlope, `hallmark` — https://github.com/Nutlope/hallmark
- Paul Bakaus, `impeccable` — https://github.com/pbakaus/impeccable
- Damir Sokolovsky, `unslop` — https://github.com/heydamir/unslop (CC BY 4.0)
- Molveau Studio, `anti-slop` + comparison guide — https://github.com/molveau/skills · https://www.molveau.ca/guides/anti-slop-skills-compared · https://www.molveau.ca/guides/ui-prompt-pack
