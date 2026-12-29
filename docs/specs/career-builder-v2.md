# Career Builder v2: Inspiration by Vertical, Google Jobs, and AI Discovery

- **Status:** Ready for implementation. Part of v1, released in 1.1.0.
- **Epic:** ATS-024. Builds on `career-site-and-fast-apply.md`, which stays in force except where this spec replaces it (§2).
- **Edition:** Community Edition for every requirement.

## 1. Goals

1. A user creates a modern, high-converting career site in minutes, starting from inspirations curated by business vertical.
2. Natural-language editing gets richer, the Rust schema stays closed (`deny_unknown_fields`), and the preview is live.
3. Public `/careers/*` routes stop being client-rendered only: server HTML from Axum, complete JSON-LD, sitemaps, real `404` and `410` answers, and the Google Indexing API through Underway.
4. Every job can be found and recommended by AI agents (ChatGPT, Claude, Gemini, Perplexity): `robots.txt`, `llms.txt`, `llms-full.txt`, and a Markdown mirror.

## 2. What this spec replaces

In `career-site-and-fast-apply.md`: the closed theme tokens and the block limit (§6.1, §6.2), the `JobPosting` JSON-LD rules (§7.7), decision A8 (§11.2), and, in §12, "more block types" and "a sitemap".

## 3. Rules for every requirement

- **The same HTML for everybody.** No user-agent detection. Bots and people get the same body.
- **Escaping.** Every value written into HTML, attributes, JSON-LD, XML, Markdown, or YAML front matter is escaped for its context, with a property test for each of these contexts (`RELIABILITY_CHECKLIST.yaml`; `career-site-and-fast-apply.md` §6.3 and §7.7). A value in a Markdown mirror or an `llms` file cannot add a heading, a link, or a front matter key.
- **Tenancy and visibility.** Every read goes through the existing public read transaction. The root index files use a named system-scope lookup that returns only organizations with a published site or an open job.
- **Language.** The headings and every fixed text of a server-rendered page follow the job's or the site's language. Non-English strings stay in `country_packs/` or `frontend/src/locales/`.

## 4. Architecture

The details are recorded in an ADR.

1. **Server HTML without Node.js in production.** For `/careers/*` this replaces ADR 0001. `ats-api` serves the first HTML of `/careers/*`, and serves `/robots.txt`, `/sitemap.xml`, `/llms.txt`, and `/llms-full.txt`. For `/careers/{org}`, `/careers/{org}/{careerSiteSlug}`, and `/careers/{org}/jobs/{jobId}` it injects into the `index.html` shell, or renders a light semantic template:
   - `<title>`, meta description, Open Graph (`og:title`, `og:description`, `og:image`), canonical link, and `hreflang`;
   - `<script type="application/ld+json">`: `JobPosting` on a job page, `Organization` on a career site;
   - semantic content visible without JavaScript, inside `<div id="root">` (replaced or hydrated by React) or served with CSS;
   - real status codes.
2. **The vertical belongs to the business unit:** `industry_vertical`, with `company_summary` and `website_url`, so that units and external clients (`is_external_client`) can differ.
3. **The Google Indexing credential is an operator setting:** `GOOGLE_INDEXING_SERVICE_ACCOUNT_JSON` and `GOOGLE_INDEXING_ENABLED=true|false`, used by an Underway worker.

## 5. Data model and block document

### 5.1 Migration

The migration takes the next free number after the newest migration on `main`.

- `business_units`:
  - `industry_vertical text` with a `CHECK` of `tech_startup`, `logistics_supply_chain`, `healthcare`, `retail_supermarkets`, `banking_fintech`, `hr_consulting`, `energy_utilities`, `education`, `manufacturing_industry`, `real_estate_construction`, `hospitality_travel`, `corporate_services`, `other`;
  - `company_summary text`, up to 1,000 characters;
  - `website_url text`, optional, `https://`, up to 512 characters.
- `jobs`: `valid_through timestamptz`, optional.

### 5.2 `valid_through` and postal code

- `valid_through` is editable while the job is `open` (other content fields are draft only), so that a posting can be extended. The change is audited and notifies the Indexing API (§8.3).
- After that date the job page still answers `200` but has no `JobPosting`, and the job leaves the sitemap and the XML feed. The date does not close the job.
- The job's postal code (`jobs.location_postal_code`), a staff-only field before this spec, becomes public (§8.1). The job editor says so next to the field.

### 5.3 `CareerSiteDocument`

In `crates/ats-core/src/career_site/document.rs`: keep `deny_unknown_fields`, and put `serde(default)` on new members so that old revisions read unchanged. In the generation schema the new members stay required.

- `CareerSiteArchetype`, with reference brands:

  | Archetype | Reference brands |
  | :--- | :--- |
  | `editorial_minimal` | Stripe, Linear, Vercel |
  | `ai_native` | Anthropic, OpenAI, Mistral |
  | `consumer_immersive` | Airbnb, Spotify, Duolingo |
  | `b2b_transparent` | HubSpot, PostHog, GitLab |
  | `fintech_modern` | Nubank, Wise, Mercury |
  | `lifestyle_retail` | Nike, Patagonia, IKEA |
  | `creative_studio` | Riot, Squarespace, A24 |
  | `mobility_frontline` | Transavia, Delaware North, Rivian |
  | `marketplace_scale` | Mercado Livre, iFood, Funda |
  | `modern_enterprise` | Credicorp, McKinsey, Oscar Health |

- `CareerSiteTheme` gains `archetype` (default `editorial_minimal`), `surface_style` (`flat`, `elevated`, `glass`, `bordered`), `corner_radius` (`sharp`, `medium`, `rounded`, `pill`), `density` (`airy`, `balanced`, `compact`), and `hero_variant` (`editorial_centered`, `split_asymmetric`, `bold_banner`, `manifesto`). It keeps `theme_mode`, `brand_primary_color` (WCAG AA 4.5:1 in `theme.rs`), `font_pair`, and `logo_url`.
- The block limit goes from `2..=8` to `2..=12`. `Hero` and `OpenRolesBoard` stay mandatory.
- New blocks:
  - `HiringProcess { title, subtitle, steps }`, 2 to 6 steps, each `{ step_number, title, description, duration_hint }`;
  - `ProblemSpaces { title, items }`, 2 to 6 `CareerSiteFeature` items;
  - `TalentPoolCta { headline, description, button_label }` (§5.4);
  - `WorkModelHighlight { title, model_summary, highlights }`, 2 to 4 `CareerSiteFeature` highlights.

### 5.4 Talent pool intake

`TalentPoolCta` needs an intake without a job, which Fast Apply does not offer. Build a job-free submission that reuses the Fast Apply confirmation, consent (purpose `talent_pool`), and limits, with erasure and expiry. Until that intake is on `main`, the editor, the presets, and the model do not offer the block. No button exists without a destination.

## 6. Inspiration catalogue

`crates/ats-core/src/career_site/inspirations.rs`, served by `GET /v1/career-site/inspirations?vertical={vertical}`. There are **three presets per vertical**, each with `id`, `name`, `reference_brands`, `why_it_converts`, `archetype`, `default_theme`, and `skeleton_blocks`.

| Vertical | Archetypes | References | Conversion focus |
| :--- | :--- | :--- | :--- |
| `tech_startup` | `editorial_minimal`, `ai_native`, `b2b_transparent` | Linear, Stripe, Anthropic, PostHog | Technical problems, stack, pay transparency |
| `logistics_supply_chain` | `mobility_frontline`, `marketplace_scale`, `modern_enterprise` | Transavia, Mercado Livre, Rivian | Jobs by region or hub, operational scale, frontline stories |
| `healthcare` | `modern_enterprise`, `consumer_immersive`, `b2b_transparent` | Oscar Health, Headspace, Oura | Human purpose, well-being, clear units and shifts |
| `retail_supermarkets` | `lifestyle_retail`, `marketplace_scale`, `mobility_frontline` | IKEA, Nike, iFood, My Jewellery | Store versus head office, very fast mobile application |
| `banking_fintech` | `fintech_modern`, `editorial_minimal`, `modern_enterprise` | Nubank, Mercury, Wise, Credicorp | Institutional trust and digital speed, career plan |
| `hr_consulting` | `b2b_transparent`, `modern_enterprise`, `editorial_minimal` | McKinsey, Bain, HubSpot, Funda | Authority, "How we hire" guide, social proof |
| `energy_utilities` | `modern_enterprise`, `mobility_frontline`, `editorial_minimal` | Patagonia, Rivian, SpaceX | Sustainable impact, safety, field engineering |
| `education` | `consumer_immersive`, `b2b_transparent`, `editorial_minimal` | Duolingo, Notion, Canva | Mission, welcoming culture, learning benefits |
| `manufacturing_industry` | `mobility_frontline`, `modern_enterprise`, `fintech_modern` | Rivian, SpaceX, Lego | Technical excellence, safety, internal growth |
| `real_estate_construction` | `marketplace_scale`, `fintech_modern`, `lifestyle_retail` | Funda, Zillow, Airbnb | Project portfolio, clear commission and benefits |
| `hospitality_travel` | `mobility_frontline`, `consumer_immersive`, `lifestyle_retail` | Airbnb, Marriott, Delaware North | Real team stories, jobs by place, mobility |
| `corporate_services`, `other` | `modern_enterprise`, `b2b_transparent`, `editorial_minimal` | Salesforce, Atlassian, Credicorp | Clear areas, detailed benefits, solid culture |

**Reference brands are plain text** ("Inspired by the style of ..."). No logo, screenshot, copied text, or claim of a partnership. Brand names never go into the model prompt or into generated copy.

## 7. Natural language and builder

### 7.1 Generation (`generate.rs`)

- Add to the prompt: `industry_vertical`, `company_summary`, `business_unit_name`, `branding_config.accent_color`, and a summary of the unit's open jobs (distinct departments, workplace types, cities).
- An optional `inspiration_preset_id` makes the model adopt that preset's archetype, tokens, and tone, and adapt the copy to the real company.
- **Prompt inputs are untrusted.** The vertical is a closed value; the summary, unit name, departments, and cities go in as `UntrustedInput`. No candidate data and no salary.
- Keep structured outputs, `validate.rs`, and the WCAG AA check.

### 7.2 Builder (`frontend/src/components/career-site/`)

- `inspiration-gallery.tsx`: on the first screen of `builder.tsx` and behind an "Explore inspirations" button, filtered by the unit's vertical, with a selector. Each card has a miniature preview, the reference brands, and **Use as a base**, which fills or generates the first revision.
- **Live preview:** manual edits show in `SiteRenderer` at once, before **Save**. Saving and publishing stay clear.
- `editor.tsx` can **add and remove** blocks, besides reordering them.
- `site-renderer.tsx` and `site-shell.tsx`: real visual variants by `archetype` and `hero_variant` with CSS variables and Tailwind 4 (high-contrast type, generous spacing, micro-transitions with `tw-animate-css`, clean card hierarchy), and the four new blocks.
- `OpenRolesBoard` gains instant text search and a `workplace_type` filter, besides `country` and `department`.
- The unit's vertical, company summary, and website are editable; the job editor has `valid_through` and the postal code note (§5.2).

## 8. Server HTML, Google Jobs, and aggregators

### 8.1 JSON-LD and XML feed (`jobs/distribution.rs`, `jobs/feed.rs`)

1. `validThrough` (ISO 8601) when `valid_through` is set and has not passed.
2. `postalCode` from `jobs.location_postal_code`, in JSON-LD and in the feed's `<postalcode>`.
3. `applicantLocationRequirements.name` is the full country name (`Brazil`, `United States`), not the ISO code. `TELECOMMUTE` only for `remote` jobs.
4. `requirements_json` as HTML (a heading and a `<ul>`) at the end of the JSON-LD `description`, equal to the visible page.
5. `directApply: true`, a safe fallback for `hiringOrganization.logo`, and `sameAs` from `website_url`.

### 8.2 Routes (`crates/ats-api/src/routes/ssr_careers.rs`)

`GET /careers/{org}`, `GET /careers/{org}/{careerSiteSlug}`, and `GET /careers/{org}/jobs/{jobId}`, built on the `PublicJob` and `PublicCareerSite` projections.

- An `open` job: **200** with title, description, Open Graph, canonical link, JSON-LD, the semantic content, and the application scripts.
- **410** only for a `closed` or `filled` job that has been public (`opened_at` is set), under its own organization's slug, in a unit that is not archived: a clean page that says the job has closed, with a link to the organization's open jobs and no `JobPosting`. The Markdown job route (§9) follows the same rule.
- Everything else that is not served gets the same **404**: a draft, a job in approval, an unpublished job, another organization's job, and an unknown ID. No answer reveals a draft.
- The JSON API keeps its `404` for every job that is not open.

### 8.3 Sitemaps and the Google Indexing API

- `GET /sitemap.xml` (an index) and `GET /careers/{org}/sitemap.xml`: published sites and `open` jobs whose `valid_through` has not passed, with `<lastmod>`.
- `crates/ats-workers/src/jobs/google_indexing.rs`: the job `GoogleIndexingNotify { url, action }`, `action` being `URL_UPDATED` or `URL_DELETED`, enqueued **in the same SQL transaction** as the state change (`jobs/workflow.rs`, `jobs/workflow/openings.rs`).
  - `URL_UPDATED`: approve, reopen, and a change of `valid_through` on an open job.
  - `URL_DELETED`: unpublish, close, fill (last open position), and archiving the business unit.
- The API is **off by default**. When `GOOGLE_INDEXING_ENABLED` is not `true`, the state change still enqueues and the worker logs and does nothing; the setting never fails a state change.
- The credential is redacted in logs, configuration errors, and `Debug` output. Quota errors back off. Tests use a fake.

## 9. AI discovery

Public, read-only, with the same visibility rules as the public pages.

1. `GET /robots.txt`: allow `Googlebot`, `OAI-SearchBot`, `GPTBot`, `ClaudeBot`, `Claude-SearchBot`, `PerplexityBot`, and `Google-Extended` on `/careers/`, `/sitemap.xml`, `/llms.txt`, `/llms-full.txt`, and `/v1/public/`. Disallow private routes (`/settings`, `/_app`, internal `/api`) and the application, confirmation, privacy portal, booking, and screening pages. A page with a token in its address is never listed anywhere. `Sitemap: https://{host}/sitemap.xml`.
2. `GET /llms.txt` and `GET /careers/{org}/llms.txt` (`text/markdown; charset=utf-8`): company or unit name, vertical, summary, links to career sites, a structured list of open jobs (title, workplace type, location, pay when public, link, `.md` link), and the public JSON endpoint `/v1/public/organizations/{org}/jobs`.
3. `GET /careers/{org}/llms-full.txt`: the full text of every open job (description, requirements, benefits, application link). The root `/llms-full.txt` is served too; an index of the organizations' files is enough, and the ADR decides its content.
4. `GET /careers/{org}/jobs/{jobId}.md`: clean Markdown with YAML front matter (`title`, `company`, `workplace_type`, `location`, `salary`, `apply_url`, `posted_at`). The job route serves the same through `Accept: text/markdown` and sends `Vary: Accept`.

These files list only fields that exist. A job without a benefits field has no benefits entry, and no field is added for these files.

## 10. Proxy and deployment

- `frontend/scripts/api-proxy.ts` (development), `frontend/e2e/static-server.ts`, and the Caddy example in `docs/deployment/install.md` (with the path table in `configuration.md`) forward `/careers/*`, `/robots.txt`, `/sitemap.xml`, `/llms.txt`, and `/llms-full.txt` to `ats-api`.
- The deployment documentation states how the API finds the built `index.html`.
- Regenerate `openapi/` and `api-types.gen.ts`.
- The 1.1.0 release notes tell operators to change their proxy.
- No environment changes are committed (`frontend/.env.example`, untracked sandbox files).

## 11. Acceptance criteria

### 11.1 Rust tests

1. The v2 document serializes and validates, old revisions read unchanged, and the generation schema requires the new members.
2. JSON-LD has `validThrough`, `postalCode`, the full country name, and the requirements in the description, and no `TELECOMMUTE` for hybrid jobs.
3. HTTP tests: `200` with JSON-LD in the HTML; `410` for the cases of §8.2; identical `404` answers for every case of §8.2; `robots.txt`; sitemaps; the `llms` files; `.md` and `Accept: text/markdown`.
4. `GoogleIndexingNotify` commits and rolls back with the state change; with the setting off it calls nothing; the credential does not appear in logs, errors, or `Debug` output.
5. A property test for each escaping context of §3.
6. The root index files list only organizations with a published site or an open job.
7. `valid_through` can be changed on an open job, the change is audited, and a passed date removes `JobPosting`, the sitemap entry, and the feed entry while the page answers `200`.
8. The talent pool intake stores nothing on a candidate before confirmation, records the `talent_pool` consent, and is covered by erasure and expiry.

### 11.2 Frontend and end-to-end

1. An inspiration loads the right theme and blocks.
2. A manual edit updates the preview without a save.
3. Adding, removing, and reordering blocks works and persists.
4. Playwright in `en-US` and `pt-BR`: every archetype and hero variant passes the contrast and accessibility checks in light and dark, on desktop and mobile.

## 12. Slices

| Slice | Content | Builds on |
| :--- | :--- | :--- |
| S1 | Contract: migration, `CareerSiteDocument` v2 (types, validator, generation schema), unit fields and `valid_through` in the API, OpenAPI, and generated types | Nothing |
| S2 | JSON-LD and XML feed (§8.1) | S1 for the two new fields |
| S3 | Inspiration catalogue, endpoint, and prompt (§6, §7.1) | S1 |
| S4 | Server HTML, `404` and `410`, proxy, static server, and deployment pages (§8.2, §10) | The ADR on the shell |
| S5 | Renderer: archetypes, hero variants, three new blocks, roles board search and filter | S1 |
| S6 | Builder: gallery, live preview, adding and removing blocks, unit fields, `valid_through` and the postal code note | S1, S3 |
| S7 | Sitemaps, `robots.txt`, `llms` files, and the Markdown mirror (§8.3, §9) | S4 |
| S8 | Google Indexing worker and enqueue points (§8.3) | S1 |
| S9 | Talent pool intake and the `TalentPoolCta` block in renderer, editor, presets, and prompt (§5.4) | S1, S5, S6 |
