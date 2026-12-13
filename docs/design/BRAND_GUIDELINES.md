# Veytor Brand Guidelines — Option 2: Nordic Precision

> **Scope:** Authoritative visual identity and brand standard for **Veytor** (independent, Global-First Open-Source AI-Native ATS). All product UI, marketing pages, documentation, GitHub assets, and agent-generated artifacts MUST comply with this specification.

## 1. Brand Positioning & Voice
- **Name:** `Veytor` (always Title Case in prose; never `VEYTOR` except inside micro-labels/badges if strictly needed, never `veytor.io` or hyphenated).
- **Default Language:** English (`en-US`).
- **Primary Tagline:** `Hire anywhere. Comply everywhere.`
- **Secondary Tagline:** `Open-source, consent-first AI recruiting built for global engineering and people teams.`
- **Voice:** Clear, direct, technical-yet-approachable, transparent. Zero corporate fluff, zero AI hype buzzwords ("revolutionary", "magic", "next-gen"). Speak like Linear, Stripe, or PostHog documentation.

## 2. Logo System & Usage Rules
The Veytor mark is a geometric **V** monogram: a white stroke and a separate Signal Teal stroke, representing precision alignment between talent and global teams.

| Asset File | Background Use | Primary Ink | Accent Ink |
| :--- | :--- | :--- | :--- |
| `assets/brand/veytor-mark-dark.svg` | Light surfaces (`#FFFFFF`, `#F8FAFC`) | `#09090B` | `#0D9488` |
| `assets/brand/veytor-mark-light.svg` | Dark surfaces (`#09090B`, `#111317`) | `#FFFFFF` | `#14B8A6` |
| `assets/brand/veytor-wordmark-dark.svg` | Light navbars, docs, PDFs | `#09090B` | `#0D9488` |
| `assets/brand/veytor-wordmark-light.svg` | Dark navbars, landing page, dark app | `#FFFFFF` | `#14B8A6` |
| `assets/brand/veytor-mark-mono-black.svg` | Monochrome print, legal docs | `#09090B` | `#09090B` |
| `assets/brand/veytor-mark-mono-white.svg` | Monochrome dark badges | `#FFFFFF` | `#FFFFFF` |
| `assets/brand/favicon.svg` | Browser tab icon | `#FFFFFF` on `#09090B` | `#14B8A6` |
| `assets/brand/github-avatar-512.png` | `github.com/veytor-app` organization avatar | `#FFFFFF` on `#09090B` | `#14B8A6` |
| `assets/brand/og-image-1200x630.png` | OpenGraph / X / LinkedIn social preview | `#FFFFFF` on `#09090B` | `#14B8A6` |

**Logo Don'ts:**
- Never add drop shadows, outer glows, gradients, or 3D bevels to the mark.
- Never stretch, rotate, or recolor the teal diagonal stroke to purple/blue/pink.
- Minimum clearspace around the mark: `0.5x` the height of the `T` bar. Minimum digital size: `20px` height for mark, `24px` height for full wordmark.

## 3. Color Palette (Obsidian + Gallery White + Signal Teal)
We follow a **70 / 20 / 10** restraint ratio: 70% neutral canvas, 20% structural slate/surface contrast, 10% Signal Teal reserved strictly for high-signal states (active match scores, verified consent, primary focus rings, active nav indicators).

- **Obsidian Black:** `#09090B` (Dark canvas / Light primary text & CTA)
- **Elevated Dark Surface:** `#111317` (Dark cards, tables, modals)
- **Dark Hairline Border:** `#27272A` (1px structural dividers in dark mode)
- **Gallery White:** `#F8FAFC` (Light canvas / Dark primary text)
- **Pure White:** `#FFFFFF` (Light cards, inputs, tables)
- **Light Hairline Border:** `#E2E8F0` (1px structural dividers in light mode)
- **Slate Muted:** `#475569` (light secondary text) / `#94A3B8` (dark secondary text)
- **Signal Teal:** `#0D9488` (light graphic accent) / `#115E59` (light text accent, ≥7:1 AAA) / `#14B8A6` (dark accent) / `#5EEAD4` (dark text accent)
- **Semantic Status Colors (used sparingly, only for status badges):**
  - Verified / Active Consent / High Match: Signal Teal (`--signal`)
  - Integrity Review / Pending Consent: Amber (`#D97706` / `#F59E0B`)
  - Destructive / Critical Error: Red (`#DC2626` / `#EF4444`)

## 4. Typography
- **Display & Headings:** `Space Grotesk` (weights 600, 700; tight tracking `-0.025em`)
- **Body & Product UI:** `Inter` (weights 400, 500, 600; body `14px` in dense app views, `16px` in marketing/docs)
- **Data, Match Scores, Audit Hashes, Code:** `JetBrains Mono` (weights 400, 500; always enable `tabular-nums` on numeric table columns)

## 5. Banned AI Clichés (Hard Reject in Code Review)
Any PR or agent output containing the following MUST be rejected:
1. Purple/violet/indigo "AI gradients" or neon glowing borders/auras.
2. Glassmorphism (`backdrop-blur` translucent floating cards over busy backgrounds).
3. Heavy blurred drop shadows (`shadow-xl` / `shadow-2xl` on normal cards — use `1px solid var(--border)` instead).
4. Emojis used as UI icons inside navigation, buttons, or table headers (always use `lucide-react` 16px/18px `strokeWidth={1.75}`).
5. Generic sparkle icons (`✨`) slapped next to every AI feature — express AI transparently through clear labels (`Explainable Match`, `Skill Relevance`, `Audit Log`).
