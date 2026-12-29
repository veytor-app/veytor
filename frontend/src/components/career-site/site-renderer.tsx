import type { ReactNode } from "react";
import { useId, useState } from "react";

import { Link } from "@tanstack/react-router";

import {
  Award,
  BookOpen,
  Briefcase,
  Calendar,
  Clock,
  Coffee,
  Compass,
  Globe,
  GraduationCap,
  Handshake,
  Heart,
  HeartPulse,
  House,
  Laptop,
  Leaf,
  Lightbulb,
  MapPin,
  Rocket,
  Shield,
  Star,
  Target,
  Users,
  Wallet,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { useCountryName } from "@/components/business-units/use-country-name";
import { searchRoles } from "@/components/career-site/role-search";
import { SITE_HEADING, SiteShell } from "@/components/career-site/site-shell";
import { ARCHETYPES, type ArchetypeStyle, CARD, CONTROL, DENSITIES, PANEL } from "@/components/career-site/site-style";
import { useJobLabels } from "@/components/jobs/job-labels";
import { JobLocation } from "@/components/jobs/job-location";
import type { components } from "@/lib/api-types.gen";
import type { CareerBlock, CareerLanguage, CareerTheme } from "@/lib/career-site";
import { cn } from "@/lib/utils";

export const careerIcons = {
  award: Award,
  book_open: BookOpen,
  briefcase: Briefcase,
  calendar: Calendar,
  clock: Clock,
  coffee: Coffee,
  compass: Compass,
  globe: Globe,
  graduation_cap: GraduationCap,
  handshake: Handshake,
  heart: Heart,
  heart_pulse: HeartPulse,
  house: House,
  laptop: Laptop,
  leaf: Leaf,
  lightbulb: Lightbulb,
  map_pin: MapPin,
  rocket: Rocket,
  shield: Shield,
  sparkles: Star,
  star: Star,
  target: Target,
  users: Users,
  wallet: Wallet,
} satisfies Record<components["schemas"]["CareerSiteIcon"], typeof Award>;

export type SiteJob = Pick<
  components["schemas"]["PublicJobSummaryBody"],
  "id" | "title" | "language" | "location" | "workplace_type" | "department" | "salary"
>;
type RoleFilters = components["schemas"]["CareerSiteRoleFilters"];
type Facets = components["schemas"]["CareerSiteJobFacets"];

export function RolesBoard({
  jobs,
  facets,
  filters,
  country,
  department,
  onCountry,
  onDepartment,
  search: initialSearch = "",
  historyIndex,
  onSearch,
  workplaceType: givenWorkplaceType,
  onWorkplaceType,
  organizationSlug,
  preview,
  language,
  children,
}: {
  jobs: SiteJob[];
  facets: Facets;
  filters: RoleFilters;
  country: string;
  department: string;
  onCountry: (value: string) => void;
  onDepartment: (value: string) => void;
  /** The search in the address. The box keeps its own text, so typing never waits for the address. */
  search?: string;
  /** Position in the browser history. When it moves, as on Back, the box takes the address's text again. */
  historyIndex?: number;
  onSearch?: (value: string) => void;
  /** Without these two the board keeps the choice itself, as in the builder's preview. */
  workplaceType?: string;
  onWorkplaceType?: (value: string) => void;
  organizationSlug: string;
  preview: boolean;
  language: CareerLanguage;
  children?: ReactNode;
}) {
  const { t } = useTranslation(undefined, { lng: language });
  const labels = useJobLabels(language);
  const countryName = useCountryName(language);
  const [box, setBox] = useState({ historyIndex, text: initialSearch });
  if (box.historyIndex !== historyIndex) setBox({ historyIndex, text: initialSearch });
  const search = box.text;
  const [ownWorkplaceType, setOwnWorkplaceType] = useState("");
  const workplaceType = givenWorkplaceType ?? ownWorkplaceType;
  const shown = searchRoles(jobs, search, workplaceType);
  return (
    <div className="grid gap-4">
      <div className="grid gap-3 @md:grid-cols-2">
        <label className="grid gap-1 text-sm @md:col-span-2">
          {t("jobs.careerSite.search")}
          <input
            type="search"
            value={search}
            onChange={(event) => {
              setBox({ historyIndex, text: event.target.value });
              onSearch?.(event.target.value);
            }}
            className={cn(CONTROL, "bg-transparent")}
            data-testid="career-search"
          />
        </label>
        <label className="grid gap-1 text-sm">
          {t("jobs.careerSite.workplaceType")}
          <select
            value={workplaceType}
            onChange={(event) => (onWorkplaceType ?? setOwnWorkplaceType)(event.target.value)}
            className={CONTROL}
            data-testid="career-workplace-type"
          >
            <option value="">{t("jobs.careerSite.allWorkplaceTypes")}</option>
            {(["remote", "hybrid", "onsite"] as const).map((value) => (
              <option key={value} value={value}>
                {labels.workplaceType(value)}
              </option>
            ))}
          </select>
        </label>
        {filters.country && (
          <label className="grid gap-1 text-sm">
            {t("jobs.careerSite.country")}
            <select
              value={country}
              onChange={(event) => onCountry(event.target.value)}
              className={CONTROL}
              data-testid="career-country"
            >
              <option value="">{t("jobs.careerSite.allCountries")}</option>
              {facets.countries.map((value) => (
                <option key={value} value={value}>
                  {countryName(value) ?? value}
                </option>
              ))}
            </select>
          </label>
        )}
        {filters.department && (
          <label className="grid gap-1 text-sm">
            {t("jobs.careerSite.department")}
            <select
              value={department}
              onChange={(event) => onDepartment(event.target.value)}
              className={CONTROL}
              data-testid="career-department"
            >
              <option value="">{t("jobs.careerSite.allDepartments")}</option>
              {facets.departments.map((value) => (
                <option key={value}>{value}</option>
              ))}
            </select>
          </label>
        )}
      </div>
      {children ??
        (shown.length === 0 ? (
          <p data-testid="career-no-roles">{t("jobs.careerSite.noRoles")}</p>
        ) : (
          <ul className={cn(PANEL, "divide-y")}>
            {shown.map((job) => (
              <li key={job.id} className="grid gap-2 p-4" data-testid={`career-role-${job.id}`}>
                <h3 className="font-semibold" lang={job.language}>
                  {preview ? (
                    job.title
                  ) : (
                    <Link
                      reloadDocument
                      to="/careers/$organizationSlug/jobs/$jobId"
                      params={{ organizationSlug, jobId: job.id }}
                      className="text-[var(--career-primary)] underline underline-offset-4"
                    >
                      {job.title}
                    </Link>
                  )}
                </h3>
                <div className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
                  <JobLocation location={job.location} testId={`career-location-${job.id}`} locale={language} />
                  {job.department && <span>{job.department}</span>}
                  <span>{labels.workplaceType(job.workplace_type)}</span>
                  {job.salary && <span className="tabular-nums">{labels.salary(job.salary)}</span>}
                </div>
              </li>
            ))}
          </ul>
        ))}
    </div>
  );
}

type Feature = components["schemas"]["CareerSiteFeature"];

function Features({ items, style, list }: { items: Feature[]; style: ArchetypeStyle; list?: string }) {
  return (
    <ul className={cn("grid", list ?? style.features)}>
      {items.map((item, index) => {
        const Icon = careerIcons[item.icon];
        return (
          // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
          <li key={`${index}:${item.title}`} className={cn(CARD, style.feature)}>
            <Icon size={18} strokeWidth={1.75} aria-hidden="true" className="text-[var(--career-primary)]" />
            <h3 className="font-semibold">{item.title}</h3>
            <p>{item.description}</p>
          </li>
        );
      })}
    </ul>
  );
}

const ENTRANCE =
  "motion-safe:animate-in motion-safe:fade-in motion-safe:slide-in-from-bottom-2 motion-safe:duration-500";

export function SiteRenderer({
  blocks,
  theme,
  language,
  name,
  roles,
  talentPoolHref,
  standalone = false,
}: {
  blocks: CareerBlock[];
  theme: CareerTheme;
  language: CareerLanguage;
  name: string;
  roles: (filters: RoleFilters) => ReactNode;
  /** The talent pool form of the published site. Without it, as in the preview, the button leads nowhere. */
  talentPoolHref?: string;
  standalone?: boolean;
}) {
  const rolesId = useId();
  const { archetype, hero_variant: hero } = theme;
  const style = ARCHETYPES[archetype];
  // The default pair is the v1 site, whose hero reads from the start edge and does not move.
  // A centered archetype also centers its banner, or the button would leave the headline's axis.
  const centered =
    (hero === "editorial_centered" && archetype !== "editorial_minimal") ||
    (hero === "bold_banner" && archetype === "consumer_immersive");
  const moves = archetype !== "editorial_minimal";
  const cta = cn(
    "inline-flex w-fit rounded-[var(--career-control-radius)] bg-[var(--career-primary)] px-4 py-2 font-medium text-[var(--career-on-primary)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--career-primary)]",
    moves && "motion-safe:transition-transform motion-safe:hover:-translate-y-0.5",
    style.cta,
  );
  const heading = cn(SITE_HEADING, style.heading);
  return (
    <SiteShell theme={theme} name={name} language={language} lang={language} standalone={standalone}>
      {blocks.map((block) => {
        const banner = block.type === "hero" && hero === "bold_banner";
        return (
          <section
            key={block.id ?? block.type}
            data-testid={`career-block-${block.type}`}
            id={block.type === "open_roles_board" ? rolesId : undefined}
            className={cn(
              "grid px-5 @lg:px-10",
              DENSITIES[theme.density],
              style.section,
              banner && "bg-[var(--career-primary)] text-[var(--career-on-primary)]",
            )}
          >
            {(() => {
              switch (block.type) {
                case "hero":
                  return (
                    <div
                      className={cn(
                        "career-hero grid gap-4",
                        moves && ENTRANCE,
                        centered && "justify-items-center text-center",
                        hero === "split_asymmetric" &&
                          "@2xl:grid-cols-[3fr_2fr] @2xl:items-end @2xl:gap-10 @2xl:text-start",
                        hero === "manifesto" &&
                          "justify-items-start border-s-8 border-[var(--career-primary)] ps-5 text-start @lg:ps-8",
                      )}
                      data-testid={`career-hero-${hero}`}
                    >
                      <h1
                        className={cn(
                          SITE_HEADING,
                          style.heroTitle,
                          hero === "manifesto" && "text-4xl leading-tight @lg:text-7xl",
                        )}
                      >
                        {block.headline}
                      </h1>
                      <div
                        className={cn(
                          "grid gap-4",
                          centered && "justify-items-center",
                          !centered && "justify-items-start",
                        )}
                      >
                        <p className={cn(style.heroText, hero === "manifesto" && "text-2xl")}>{block.subheadline}</p>
                        <a
                          href={`#${rolesId}`}
                          className={cn(
                            cta,
                            banner &&
                              "bg-[var(--career-surface)] text-[var(--career-primary)] focus-visible:outline-[var(--career-on-primary)]",
                          )}
                        >
                          {block.cta_label}
                        </a>
                      </div>
                    </div>
                  );
                case "stats_strip":
                  return (
                    <ul className={cn("grid", style.stats)}>
                      {block.items.map((item, index) => (
                        // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
                        <li key={`${index}:${item.label}`} className={style.stat}>
                          <strong className={style.statValue}>{item.value}</strong>
                          <span>{item.label}</span>
                        </li>
                      ))}
                    </ul>
                  );
                case "culture_values":
                case "benefits_grid":
                  return (
                    <>
                      <h2 className={heading}>{block.title}</h2>
                      <Features items={block.items} style={style} />
                    </>
                  );
                case "problem_spaces":
                  // Problems read as a numbered agenda, not as another grid of benefits.
                  return (
                    <>
                      <h2 className={heading}>{block.title}</h2>
                      <ol className="grid gap-x-8 text-start @2xl:grid-cols-2">
                        {block.items.map((item, index) => {
                          const Icon = careerIcons[item.icon];
                          return (
                            // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
                            <li key={`${index}:${item.title}`} className="grid gap-2 border-t-2 py-4">
                              <h3 className="flex items-center gap-2 text-lg font-semibold">
                                <Icon
                                  size={20}
                                  strokeWidth={1.75}
                                  aria-hidden="true"
                                  className="shrink-0 text-[var(--career-primary)]"
                                />
                                {item.title}
                              </h3>
                              <p>{item.description}</p>
                            </li>
                          );
                        })}
                      </ol>
                    </>
                  );
                case "work_model_highlight":
                  return (
                    <>
                      <h2 className={heading}>{block.title}</h2>
                      <div className="grid w-full gap-5">
                        <p className="max-w-prose text-lg whitespace-pre-line">{block.model_summary}</p>
                        <Features items={block.highlights} style={style} />
                      </div>
                    </>
                  );
                case "hiring_process":
                  return (
                    <>
                      <h2 className={heading}>{block.title}</h2>
                      <div className="grid w-full gap-5 text-start">
                        {block.subtitle && <p className="max-w-prose">{block.subtitle}</p>}
                        <ol className="grid gap-3">
                          {block.steps.map((step, index) => (
                            <li
                              // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
                              key={`${index}:${step.title}`}
                              className={cn(CARD, "grid grid-cols-[auto_1fr] gap-x-4 p-4")}
                            >
                              <span
                                aria-hidden="true"
                                className="row-span-3 grid size-9 place-items-center rounded-[var(--career-control-radius)] bg-[var(--career-primary)] font-mono text-[var(--career-on-primary)]"
                              >
                                {step.step_number}
                              </span>
                              <h3 className="font-semibold">{step.title}</h3>
                              <p>{step.description}</p>
                              {step.duration_hint && <p className="mt-1 font-mono text-sm">{step.duration_hint}</p>}
                            </li>
                          ))}
                        </ol>
                      </div>
                    </>
                  );
                case "team_testimonials":
                  return (
                    <>
                      <h2 className={heading}>{block.title}</h2>
                      <div className="grid gap-4 text-start @lg:grid-cols-2">
                        {block.items.map((item, index) => (
                          <figure
                            // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
                            key={`${index}:${item.author_name}`}
                            className="border-s-2 border-[var(--career-primary)] ps-4"
                          >
                            <blockquote className="text-lg whitespace-pre-line">{item.quote}</blockquote>
                            <figcaption className="mt-3 text-sm">
                              {[item.author_name, item.author_role].filter(Boolean).join(" · ")}
                            </figcaption>
                          </figure>
                        ))}
                      </div>
                    </>
                  );
                case "faq_accordion":
                  return (
                    <>
                      <h2 className={heading}>{block.title}</h2>
                      <div className="w-full divide-y border-y text-start">
                        {block.items.map((item, index) => (
                          // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
                          <details key={`${index}:${item.question}`} className="py-3">
                            <summary className="cursor-pointer font-medium">{item.question}</summary>
                            <p className="mt-2 whitespace-pre-line">{item.answer}</p>
                          </details>
                        ))}
                      </div>
                    </>
                  );
                case "cta_banner":
                  return (
                    <>
                      <h2 className={heading}>{block.headline}</h2>
                      <a className={cn(cta, style.ctaPlace)} href={`#${rolesId}`}>
                        {block.button_label}
                      </a>
                    </>
                  );
                case "talent_pool_cta":
                  return (
                    <>
                      <h2 className={heading}>{block.headline}</h2>
                      <p className="max-w-prose whitespace-pre-line">{block.description}</p>
                      {talentPoolHref ? (
                        // A full load: the server answers the form's address with `noindex`.
                        <a className={cn(cta, style.ctaPlace)} href={talentPoolHref} data-testid="career-talent-pool">
                          {block.button_label}
                        </a>
                      ) : (
                        <span className={cn(cta, style.ctaPlace)} data-testid="career-talent-pool">
                          {block.button_label}
                        </span>
                      )}
                    </>
                  );
                case "open_roles_board":
                  return (
                    <>
                      <h2 className={heading}>{block.title}</h2>
                      <div className="w-full min-w-0 text-start">{roles(block.filters)}</div>
                    </>
                  );
              }
            })()}
          </section>
        );
      })}
    </SiteShell>
  );
}
