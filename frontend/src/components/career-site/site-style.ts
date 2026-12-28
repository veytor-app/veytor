/**
 * What a published site's theme looks like. Surface, corners and density are CSS variables and
 * spacing; each archetype is one set of classes. The API fills the members a v1 document lacks, and
 * `bordered` with `editorial_minimal` is the look such a site always had.
 */
import type { components } from "@/lib/api-types.gen";

type Schema = components["schemas"];
type CareerArchetype = Schema["CareerSiteArchetype"];
type CornerRadius = Schema["CareerSiteCornerRadius"];
type Density = Schema["CareerSiteDensity"];
type SurfaceStyle = Schema["CareerSiteSurfaceStyle"];

export const CARD =
  "rounded-[var(--career-radius)] border-[length:var(--career-card-border-width)] border-[var(--career-card-border)] bg-[var(--career-card-fill)] shadow-[var(--career-card-shadow)] backdrop-blur-[var(--career-card-blur)]";

/** A framed list. Its links take the brand color, which is only checked against the bare surface. */
export const PANEL =
  "rounded-[var(--career-radius)] border-[length:var(--career-card-border-width)] border-[var(--career-card-border)] shadow-[var(--career-card-shadow)]";

export const CONTROL =
  "rounded-[var(--career-control-radius)] border border-[var(--career-control-border)] p-2 focus-visible:outline-2 focus-visible:outline-[var(--career-primary)]";

const mix = (ink: number) => `color-mix(in srgb, var(--career-ink) ${ink}%, var(--career-surface))`;

export const RADII: Record<CornerRadius, { card: string; control: string }> = {
  sharp: { card: "0px", control: "0px" },
  medium: { card: "var(--radius-md)", control: "var(--radius-md)" },
  rounded: { card: "1rem", control: "0.75rem" },
  pill: { card: "1.75rem", control: "9999px" },
};

export const SURFACES: Record<SurfaceStyle, Record<"width" | "border" | "fill" | "shadow" | "blur", string>> = {
  // No border: a light tint sets a card apart. The framed list stays on the bare surface.
  flat: {
    width: "0px",
    border: "transparent",
    fill: "color-mix(in srgb, var(--career-ink) 6%, transparent)",
    shadow: "none",
    blur: "0px",
  },
  elevated: { width: "1px", border: mix(12), fill: "var(--career-surface)", shadow: "var(--shadow-card)", blur: "0px" },
  glass: {
    width: "1px",
    border: mix(18),
    fill: "color-mix(in srgb, var(--career-ink) 5%, transparent)",
    shadow: "none",
    blur: "8px",
  },
  bordered: { width: "1px", border: mix(25), fill: "transparent", shadow: "none", blur: "0px" },
};

export const DENSITIES: Record<Density, string> = {
  airy: "gap-8 py-12 @lg:py-20",
  balanced: "gap-5 py-8 @lg:py-12",
  compact: "gap-3 py-5 @lg:py-7",
};

export type ArchetypeStyle = {
  /** Every block's section, besides its density. */
  section: string;
  /** Block headings. */
  heading: string;
  heroTitle: string;
  heroText: string;
  cta: string;
  /** Where the closing banner's button sits. */
  ctaPlace: string;
  features: string;
  feature: string;
  stats: string;
  stat: string;
  statValue: string;
};

const DEFAULT: ArchetypeStyle = {
  section: "border-b",
  heading: "text-2xl",
  heroTitle: "text-3xl @lg:text-5xl",
  heroText: "max-w-prose text-lg",
  cta: "",
  ctaPlace: "justify-self-start",
  features: "gap-3 @lg:grid-cols-2",
  feature: "grid gap-2 p-4",
  stats: "grid-cols-2 gap-4 @lg:grid-cols-4",
  stat: "grid gap-1",
  statValue: "font-mono text-2xl",
};

export const ARCHETYPES: Record<CareerArchetype, ArchetypeStyle> = {
  editorial_minimal: DEFAULT,
  // Quiet and typographic: light display type and features as one reading column.
  ai_native: {
    ...DEFAULT,
    section: "border-b @3xl:px-24",
    heading: "text-2xl font-normal",
    heroTitle: "text-4xl font-normal @lg:text-6xl",
    heroText: "max-w-xl text-xl",
    features: "gap-3",
    feature: "grid gap-2 p-5",
    stats: "grid-cols-2 gap-6",
    statValue: "font-mono text-xl",
  },
  // Big, warm and centered.
  consumer_immersive: {
    ...DEFAULT,
    section: "text-center justify-items-center",
    heading: "text-3xl font-extrabold @lg:text-4xl",
    heroTitle: "text-4xl font-extrabold @lg:text-7xl",
    heroText: "max-w-prose text-xl",
    cta: "px-8 py-3 text-lg",
    ctaPlace: "justify-self-center",
    features: "w-full gap-4 @lg:grid-cols-3",
    feature: "grid justify-items-center gap-3 p-6",
    stats: "w-full auto-cols-fr grid-flow-row grid-cols-2 gap-6 @lg:grid-flow-col @lg:grid-cols-none",
    statValue: "text-4xl font-extrabold text-[var(--career-primary)]",
  },
  // A handbook: the heading beside its content, figures in a ruled table.
  b2b_transparent: {
    ...DEFAULT,
    section: "border-b @3xl:grid-cols-[14rem_minmax(0,1fr)] @3xl:items-start @3xl:[&>.career-hero]:col-span-2",
    heading: "text-xl",
    features: "gap-3 @lg:grid-cols-2",
    stats: "grid-cols-2 border-t @3xl:col-span-2",
    stat: "grid gap-1 border-b py-3 pe-3",
    statValue: "font-mono text-xl",
  },
  // Precise: tight type and a brand-colored edge on every card.
  fintech_modern: {
    ...DEFAULT,
    heading: "text-2xl tracking-tighter",
    heroTitle: "text-4xl tracking-tighter @lg:text-6xl",
    features: "gap-4 @lg:grid-cols-2",
    feature: "grid gap-3 border-t-4 border-t-[var(--career-primary)] p-5",
    stats: "grid-cols-2 gap-4 @lg:grid-cols-4",
    stat: "grid gap-1 border-s-2 border-s-[var(--career-primary)] ps-3",
    statValue: "font-mono text-3xl tabular-nums",
  },
  // A store front: capitals, open space, no rules between blocks.
  lifestyle_retail: {
    ...DEFAULT,
    section: "",
    heading: "text-2xl font-extrabold uppercase",
    heroTitle: "text-4xl font-extrabold uppercase @lg:text-7xl",
    cta: "px-8 py-3 uppercase",
    features: "gap-4 @lg:grid-cols-3",
    feature: "grid content-start gap-3 p-6",
    statValue: "text-4xl font-extrabold",
  },
  // Poster-like: oversized titles and heavy rules.
  creative_studio: {
    ...DEFAULT,
    section: "border-b-4 border-b-[var(--career-ink)]",
    heading: "text-3xl @lg:text-5xl",
    heroTitle: "text-5xl leading-none @lg:text-8xl",
    heroText: "max-w-md text-xl",
    features: "gap-px",
    feature: "grid gap-2 border-x-0 px-3 py-5 @lg:grid-cols-[2rem_1fr_2fr] @lg:items-baseline",
    stats: "grid-cols-1 gap-4 @lg:grid-cols-2",
    statValue: "font-[family-name:var(--career-heading)] text-5xl",
  },
  // For a phone in one hand: one column, large targets, the icon beside the text.
  mobility_frontline: {
    ...DEFAULT,
    section: "border-b-2",
    heading: "text-2xl font-bold",
    heroTitle: "text-4xl font-bold @lg:text-5xl",
    heroText: "max-w-prose text-xl",
    cta: "w-full justify-center py-4 text-lg @lg:w-fit @lg:px-10",
    features: "gap-3",
    feature: "grid grid-cols-[auto_1fr] items-center gap-x-4 gap-y-1 p-4 [&>svg]:row-span-2 [&>svg]:size-8",
    stats: "grid-cols-2 gap-3",
    stat: "grid gap-1 border-s-4 border-s-[var(--career-primary)] ps-3",
    statValue: "text-3xl font-bold",
  },
  // Dense: much on one screen.
  marketplace_scale: {
    ...DEFAULT,
    heading: "text-xl",
    heroTitle: "text-3xl @lg:text-4xl",
    heroText: "max-w-prose",
    features: "gap-2 @md:grid-cols-2 @3xl:grid-cols-3",
    feature: "grid content-start gap-1 p-3 text-sm",
    stats: "grid-cols-2 gap-2 @lg:grid-cols-4",
    stat: "flex flex-wrap items-baseline gap-2 rounded-[var(--career-radius)] border px-3 py-2",
    statValue: "font-mono text-lg",
  },
  // Institutional: centered headings over a short brand rule.
  modern_enterprise: {
    ...DEFAULT,
    ctaPlace: "justify-self-center",
    heading:
      "text-center text-2xl after:mx-auto after:mt-3 after:block after:h-1 after:w-12 after:bg-[var(--career-primary)]",
    features: "gap-4 @lg:grid-cols-3",
    feature: "grid content-start gap-2 p-5",
    stats: "grid-cols-2 gap-4 text-center @lg:grid-flow-col @lg:auto-cols-fr @lg:grid-cols-none",
    statValue: "font-[family-name:var(--career-heading)] text-3xl",
  },
};
