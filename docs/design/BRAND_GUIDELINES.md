# Veytor Brand Guidelines: The Overlap

> **Scope:** the authoritative visual identity of **Veytor**. Product UI, marketing pages, documentation, GitHub assets, and generated artifacts MUST follow it.

## 1. The Idea
A person and a role are two shapes. Hiring is finding where they overlap, and being able to say why. Everything in the identity repeats that idea: the logo is two ribbons that cross, the match score is two discs that overlap more as the score rises, and the Overview shows people moving through one continuous ribbon.

- **Name:** `Veytor`, always in title case. Never `VEYTOR`, `veytor.io`, or hyphenated.
- **Tagline:** `Find the right people. Know why.` (`common.tagline` in the locale bundles)
- **Promise:** `The open-source hiring platform that shows its reasoning and respects consent.`
- **Default language:** English (`en-US`).
- **Voice:** clear, direct, warm. Say what happened and what to do next. No hype words ("revolutionary", "magic", "next-gen").

## 2. Logo
The mark is a **V** made of two ribbons. The left one, cobalt, is the person; the right one, ember, is the role; the triangle where they cross is the match.

| Asset file | Use on | Person | Role | Match and name |
| :--- | :--- | :--- | :--- | :--- |
| `assets/brand/veytor-mark-dark.svg`, `veytor-wordmark-dark.svg` | Light surfaces | `#1B3BDC` | `#FF6B3D` | `#0C1230` |
| `assets/brand/veytor-mark-light.svg`, `veytor-wordmark-light.svg` | Ink and dark surfaces | `#7F9CFF` | `#FF8458` | `#FFFFFF` |
| `assets/brand/veytor-mark-mono-black.svg`, `veytor-mark-mono-white.svg` | One-colour print and badges | 55% | 55% | 100% |
| `assets/brand/favicon.svg`, `favicon-32.png`, `apple-touch-icon-180.png`, `github-avatar-512.png` | Browser, home screen, GitHub | the light mark on ink | | |
| `assets/brand/og-image-1200x630.png` | Link previews | the mark, the name, and the tagline on ink | | |

- The name in the wordmark is drawn as paths (Bricolage Grotesque Bold), so it looks the same without the font.
- In a Markdown file, show the wordmark with a `<picture>` element that has both versions, as `README.md` does.
- Clear space around the mark: the width of one ribbon. Smallest size: 20 px for the mark, 24 px high for the wordmark.
- Never recolour, reorder, outline, rotate, or stretch the ribbons, and never add shadows, glows, or gradients.

## 3. Color
Cobalt frames the app and says "act here". Paper and ink do the reading. Ember says "this waits for you". Jade is a fact that was verified.

| Role | Token | Light | Dark |
| :--- | :--- | :--- | :--- |
| Paper, the canvas | `--background` | `#F4F6FB` | `#0B0E1D` |
| Card | `--card` | `#FFFFFF` | `#131830` |
| Frame: the menu and the edge around the page | `--sidebar` | `#1B3BDC` | `#18257F` |
| Ink: brand panels in both themes | `--ink` | `#0C1230` | `#070A17` |
| Text / secondary text | `--foreground` / `--muted-foreground` | `#0C1230` / `#515B7A` | `#EEF1FB` / `#A3ACC9` |
| Cobalt: main action, link, focus | `--primary`, `--ring` | `#1B3BDC` | `#7F9CFF` |
| Ember: waits for you | `--ember` (graphic), `--ember-foreground` (text) | `#FF6B3D`, `#A5330B` | `#FF8458`, `#FFB599` |
| Jade: active consent, high match, hired | `--signal` (graphic), `--signal-foreground` (text) | `#0E8A5F`, `#0A5C40` | `#35C391`, `#7CE3BD` |
| Amber: integrity review, overdue | `--warning` | `#A34F05` | `#F5B04C` |
| Red: destructive, error | `--destructive` | `#C81E3E` | `#F0526B` |

- `--ember` and `--signal` are for graphics. Text uses their `-foreground` pair.
- **Stage ramp:** `--stage-1` to `--stage-6`, then `--stage-hired` and `--stage-rejected`. An application's journey always runs through these colors in this order, as fills, next to a written stage name. Color is never the only sign.
- An element on ink sets the `dark` class, so its content uses the dark tokens in both themes.

## 4. Typography
- **Display:** Bricolage Grotesque (variable), weight 600 to 700. Page titles, section titles, large numbers.
- **Text and UI:** Hanken Grotesk (variable), weight 400 to 700. 15 px in dense views, 13 px for labels, 16 to 18 px for navigation and descriptions.
- **Code only:** JetBrains Mono, for code, keys, hashes, and endpoints. Numbers in tables, scores, and dates use the text face with `tabular-nums`.
- All fonts are self-hosted under the SIL Open Font License.

## 5. Shape, Depth, and Motion
- Controls have a 14 px radius, cards 22 px, dialogs and panels 30 px, the page 32 px. Statuses and counts are pills. A person's avatar is a soft square.
- Controls are large: a button or field is 44 px high, 40 px in a toolbar, never under 32 px.
- The app is a sheet of paper on a cobalt frame, and **the open item of the menu is a piece of that sheet**: it has the page's colour and flows into the page through two inverted corners. This is the overlap again, and no other element uses the shape.
- Cards have a 1 px border and the soft `shadow-card`; menus, dialogs, and drawers float on `shadow-overlay`. There are no other shadows.
- Motion explains: the ribbons meet, the flow grows from its start. It runs once, takes at most a second and a half, and stops for people who ask for reduced motion.

## 6. Writing in the Identity
- Lead with what the reader gets, then how it works. A headline is a short sentence with a full stop, like the tagline.
- Say "person", "candidate", or the name, never "resource" or "profile". Say "match", never "AI magic".
- A score is always shown with its reason or a link to it. A rejection is always a person's decision, and the text says so.
- Buttons are verbs ("Invite a teammate"). An error says what happened and what to do next.
- Emails, documents, release notes, and pictures use the same name, tagline, logo files, and colors as the product.

## 7. Hard Rejects in Review
1. Purple "AI" gradients, neon borders, glows, and gradients on surfaces.
2. Glassmorphism (`backdrop-blur`).
3. Any shadow other than the three tokens in section 5.
4. Emojis as icons. Use `lucide-react` at 16 or 18 px with `strokeWidth={1.75}`.
5. Sparkle icons on AI features. Name what the feature does ("Match score", "Skill relevance").
6. Pictures of the person a score belongs to: avatars show initials only.
