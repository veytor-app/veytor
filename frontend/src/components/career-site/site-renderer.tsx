import type { CSSProperties, ReactNode } from "react";
import { useId } from "react";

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
import { useJobLabels } from "@/components/jobs/job-labels";
import { JobLocation } from "@/components/jobs/job-location";
import type { components } from "@/lib/api-types.gen";
import type { CareerBlock, CareerLanguage, CareerTheme } from "@/lib/career-site";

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
  organizationSlug: string;
  preview: boolean;
  language: CareerLanguage;
  children?: ReactNode;
}) {
  const { t } = useTranslation(undefined, { lng: language });
  const labels = useJobLabels(language);
  const countryName = useCountryName(language);
  return (
    <div className="grid gap-4">
      <div className="grid gap-3 @md:grid-cols-2">
        {filters.country && (
          <label className="grid gap-1 text-sm">
            {t("jobs.careerSite.country")}
            <select
              value={country}
              onChange={(event) => onCountry(event.target.value)}
              className="rounded-md border border-[var(--career-control-border)] p-2 focus-visible:outline-2 focus-visible:outline-[var(--career-primary)]"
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
              className="rounded-md border border-[var(--career-control-border)] p-2 focus-visible:outline-2 focus-visible:outline-[var(--career-primary)]"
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
        (jobs.length === 0 ? (
          <p>{t("jobs.careerSite.noRoles")}</p>
        ) : (
          <ul className="divide-y rounded-md border">
            {jobs.map((job) => (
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
                  {job.salary && <span className="font-mono tabular-nums">{labels.salary(job.salary)}</span>}
                </div>
              </li>
            ))}
          </ul>
        ))}
    </div>
  );
}

export function SiteRenderer({
  blocks,
  theme,
  language,
  name,
  roles,
  standalone = false,
}: {
  blocks: CareerBlock[];
  theme: CareerTheme;
  language: CareerLanguage;
  name: string;
  roles: (filters: RoleFilters) => ReactNode;
  standalone?: boolean;
}) {
  const { t } = useTranslation(undefined, { lng: language });
  const rolesId = useId();
  const surface = theme.surfaces[theme.theme_mode];
  const style = {
    "--career-surface": surface.surface,
    "--career-ink": surface.body_text,
    "--career-primary": theme.palette.primary,
    "--career-control-border": "color-mix(in srgb, var(--career-ink) 55%, var(--career-surface))",
    "--career-on-primary": theme.palette.on_primary,
    colorScheme: theme.theme_mode,
    fontFamily: theme.font_pair === "veytor" ? "var(--font-sans)" : "system-ui, sans-serif",
    "--career-heading":
      theme.font_pair === "system_serif"
        ? "Georgia, serif"
        : theme.font_pair === "system_sans"
          ? "system-ui, sans-serif"
          : "var(--font-display)",
  } as CSSProperties;
  const heading = "font-[family-name:var(--career-heading)] font-semibold tracking-tight";
  const cta =
    "inline-flex w-fit rounded-md bg-[var(--career-primary)] px-4 py-2 font-medium text-[var(--career-on-primary)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--career-primary)]";
  return (
    <article
      lang={language}
      style={style}
      className="bg-[var(--career-surface)] break-words text-[var(--career-ink)] [--border:color-mix(in_srgb,var(--career-ink)_25%,var(--career-surface))] [--muted-foreground:var(--career-ink)] [--background:var(--career-surface)] [--foreground:var(--career-ink)] [--card:var(--career-surface)] [--card-foreground:var(--career-ink)] [--secondary:var(--career-surface)] [--secondary-foreground:var(--career-ink)] [--input:var(--career-control-border)] [--ring:var(--career-primary)] [&_h3]:font-[family-name:var(--career-heading)]"
      data-testid="career-site-renderer"
    >
      <div className={standalone ? "@container mx-auto min-h-dvh max-w-4xl" : "@container"}>
        <header className="flex items-center gap-3 border-b px-5 py-4 @lg:px-10">
          {theme.logo_url && standalone && (
            <img
              src={theme.logo_url}
              alt=""
              referrerPolicy="no-referrer"
              className="max-h-10 max-w-32 object-contain"
            />
          )}
          <span className={`${heading} text-lg`}>{name}</span>
          {theme.logo_url && !standalone && <span className="text-xs">{t("jobs.careerSite.logoPublicOnly")}</span>}
        </header>
        {blocks.map((block) => (
          <section
            key={block.id ?? block.type}
            data-testid={`career-block-${block.type}`}
            id={block.type === "open_roles_board" ? rolesId : undefined}
            className="grid gap-5 border-b px-5 py-8 @lg:px-10 @lg:py-12"
          >
            {(() => {
              switch (block.type) {
                case "hero":
                  return (
                    <div className="grid gap-4">
                      <h1 className={`${heading} text-3xl @lg:text-5xl`}>{block.headline}</h1>
                      <p className="max-w-prose text-lg">{block.subheadline}</p>
                      <a href={`#${rolesId}`} className={cta}>
                        {block.cta_label}
                      </a>
                    </div>
                  );
                case "stats_strip":
                  return (
                    <ul className="grid grid-cols-2 gap-4 @lg:grid-cols-4">
                      {block.items.map((item, index) => (
                        // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
                        <li key={`${index}:${item.label}`} className="grid gap-1">
                          <strong className="font-mono text-2xl">{item.value}</strong>
                          <span>{item.label}</span>
                        </li>
                      ))}
                    </ul>
                  );
                case "culture_values":
                case "benefits_grid":
                  return (
                    <>
                      <h2 className={`${heading} text-2xl`}>{block.title}</h2>
                      <ul className="grid gap-3 @lg:grid-cols-2">
                        {block.items.map((item, index) => {
                          const Icon = careerIcons[item.icon];
                          return (
                            // biome-ignore lint/suspicious/noArrayIndexKey: Immutable ordered block items have no IDs.
                            <li key={`${index}:${item.title}`} className="grid gap-2 rounded-md border p-4">
                              <Icon
                                size={18}
                                strokeWidth={1.75}
                                aria-hidden="true"
                                className="text-[var(--career-primary)]"
                              />
                              <h3 className="font-semibold">{item.title}</h3>
                              <p>{item.description}</p>
                            </li>
                          );
                        })}
                      </ul>
                    </>
                  );
                case "team_testimonials":
                  return (
                    <>
                      <h2 className={`${heading} text-2xl`}>{block.title}</h2>
                      <div className="grid gap-4 @lg:grid-cols-2">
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
                      <h2 className={`${heading} text-2xl`}>{block.title}</h2>
                      <div className="divide-y border-y">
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
                      <h2 className={`${heading} text-2xl`}>{block.headline}</h2>
                      <a className={cta} href={`#${rolesId}`}>
                        {block.button_label}
                      </a>
                    </>
                  );
                case "open_roles_board":
                  return (
                    <>
                      <h2 className={`${heading} text-2xl`}>{block.title}</h2>
                      {roles(block.filters)}
                    </>
                  );
              }
            })()}
          </section>
        ))}
      </div>
    </article>
  );
}
