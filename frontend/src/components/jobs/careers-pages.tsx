import type { ReactNode } from "react";

import { type UseQueryResult, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { ArrowLeft } from "lucide-react";
import { useTranslation } from "react-i18next";

import { SiteShell } from "@/components/career-site/site-shell";
import { CareersLanguage } from "@/components/careers/careers-language";
import { LocaleSwitcher } from "@/components/shell/locale-switcher";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { ThemeToggle } from "@/components/theme/theme-toggle";
import { Button } from "@/components/ui/button";
import { isApiError } from "@/lib/api-client";
import { jobPageHead, namedPageHead } from "@/lib/careers/page-head";
import { usePageHead, useServerPageTakeover } from "@/lib/careers/use-careers-page";
import {
  careersCountriesQueryOptions,
  careersQueryOptions,
  type PublicJobSummary,
  publicCareerSite,
  publicCareerSites,
  publicJobQueryOptions,
} from "@/lib/jobs/careers";
import { jsonLd } from "@/lib/json-ld";

import { useJobLabels } from "./job-labels";
import { JobLocation } from "./job-location";
import { normalizeLineEndings, USER_CONTENT } from "./user-content";

export function CareersList({ organizationSlug }: { organizationSlug: string }) {
  const { t } = useTranslation();
  const query = useQuery(careersQueryOptions(organizationSlug));
  const sites = useQuery(publicCareerSites(organizationSlug));
  const name = query.data?.organization.name;
  usePageHead(
    name ? { ...namedPageHead(name), canonical: `${window.location.origin}/careers/${organizationSlug}` } : "keep",
  );
  const settled = !query.isPending && !query.isFetching && !sites.isPending && !sites.isFetching;
  useServerPageTakeover(settled);

  if (query.isPending || query.isFetching) return <CareersStatus query={query} />;
  if (sites.isPending || sites.isFetching) return <CareersStatus query={sites} />;
  const listings = sites.data?.items ?? [];
  const missingJobs = isApiError(query.error) && query.error.status === 404;
  const missingSites = isApiError(sites.error) && sites.error.status === 404;
  if (!query.isSuccess && !(missingJobs && listings.length > 0)) return <CareersStatus query={query} />;
  if (!sites.isSuccess && !missingSites) return <CareersStatus query={sites} />;
  const organization = query.data?.organization;
  const items = query.data?.items ?? [];
  return (
    <div className="grid gap-6" data-testid="careers-list">
      <div className="space-y-1">
        {organization && (
          <p className="text-muted-foreground text-sm" {...USER_CONTENT}>
            {organization.name}
          </p>
        )}
        <h1 className="text-3xl font-semibold sm:text-4xl">{t("jobs.careers.openRoles")}</h1>
      </div>
      {listings.length > 0 && (
        <section className="grid gap-3">
          <h2 className="font-display text-xl font-semibold">{t("jobs.careerSite.sites")}</h2>
          <ul className="bg-card divide-y shadow-card rounded-xl border">
            {listings.map((site) => (
              <li key={site.career_site_slug} className="p-4">
                <Link
                  reloadDocument
                  to="/careers/$organizationSlug/$careerSiteSlug"
                  params={{ organizationSlug, careerSiteSlug: site.career_site_slug }}
                  className="font-medium underline underline-offset-4"
                  data-testid={`career-site-link-${site.career_site_slug}`}
                >
                  {site.display_name}
                </Link>
              </li>
            ))}
          </ul>
        </section>
      )}
      {items.length > 0 && (
        <ul className="bg-card divide-y shadow-card rounded-xl border">
          {items.map((job) => (
            <li key={job.id} className="grid gap-2 px-4 py-4 sm:px-5" data-testid={`careers-job-${job.id}`}>
              <h2 className="text-lg font-semibold">
                <Link
                  to="/careers/$organizationSlug/jobs/$jobId"
                  params={{ organizationSlug, jobId: job.id }}
                  className="text-foreground break-words hover:underline focus-visible:outline-2"
                  data-testid={`careers-job-link-${job.id}`}
                  lang={job.language}
                  {...USER_CONTENT}
                >
                  {job.title}
                </Link>
              </h2>
              <JobMetadata job={job} />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

type CareersJobProps = {
  organizationSlug: string;
  jobId: string;
  attribution: { ref?: string; utm_source?: string };
};

/** The job page, in the job's language. */
export function CareersJob(props: CareersJobProps) {
  const { data } = useQuery(publicJobQueryOptions(props.organizationSlug, props.jobId));
  // Keyed by the job: the next one never starts in this one's language.
  return (
    <CareersLanguage key={props.jobId} language={data?.language}>
      <JobPage {...props} />
    </CareersLanguage>
  );
}

function JobPage({ organizationSlug, jobId, attribution }: CareersJobProps) {
  const { t } = useTranslation();
  const query = useQuery(publicJobQueryOptions(organizationSlug, jobId));
  const careerSiteSlug = query.data?.career_site_slug ?? null;
  const site = useQuery({
    ...publicCareerSite(organizationSlug, careerSiteSlug ?? ""),
    enabled: careerSiteSlug !== null,
  });
  const ready = query.isSuccess && !query.isFetching && (careerSiteSlug === null || !site.isPending);
  const logo = site.data?.theme.logo_url;
  usePageHead(
    ready
      ? {
          ...jobPageHead({
            title: query.data.title,
            unit: query.data.business_unit.display_name,
            description: query.data.description,
          }),
          image: logo ?? undefined,
          canonical: `${window.location.origin}/careers/${organizationSlug}/jobs/${jobId}`,
        }
      : "keep",
  );
  useServerPageTakeover(ready);
  if (!query.isSuccess || query.isFetching || (careerSiteSlug !== null && site.isPending)) {
    return (
      <CareersChrome>
        <CareersStatus query={query.isSuccess && !query.isFetching ? site : query} />
      </CareersChrome>
    );
  }
  const job = query.data;
  // The theme is decoration: when the site cannot be read, the job stays readable in the app's own look.
  const published = careerSiteSlug === null ? undefined : site.data;
  const back = (
    <>
      <ArrowLeft aria-hidden="true" size={16} strokeWidth={1.75} />
      {t("jobs.careers.back")}
    </>
  );

  const page = (
    <div className="grid gap-6" data-testid="careers-job">
      {job.posting_json_ld ? (
        <script type="application/ld+json" data-testid="careers-json-ld">
          {jsonLd(job.posting_json_ld)}
        </script>
      ) : null}
      <Button asChild size="sm" variant="ghost" className="-ms-2 w-fit">
        {published ? (
          <Link
            to="/careers/$organizationSlug/$careerSiteSlug"
            params={{ organizationSlug, careerSiteSlug: published.career_site_slug }}
            data-testid="careers-back"
          >
            {back}
          </Link>
        ) : (
          <Link to="/careers/$organizationSlug" params={{ organizationSlug }} data-testid="careers-back">
            {back}
          </Link>
        )}
      </Button>
      <div className="grid gap-3 border-b pb-6">
        <h1 lang={job.language} className="text-3xl font-semibold break-words sm:text-4xl" {...USER_CONTENT}>
          {job.title}
        </h1>
        <JobMetadata job={job} />
        <Button asChild size="lg" className="mt-1 w-full sm:w-fit">
          <Link
            to="/careers/$organizationSlug/jobs/$jobId/apply"
            params={{ organizationSlug, jobId }}
            search={attribution}
            data-testid="careers-apply"
          >
            {t("jobs.fastApply.apply")}
          </Link>
        </Button>
      </div>
      <section aria-labelledby="careers-description-title" className="grid max-w-prose gap-3">
        <h2 id="careers-description-title" className="text-xl font-semibold">
          {t("jobs.editor.sections.description")}
        </h2>
        <div className="space-y-4 break-words" data-testid="careers-description" lang={job.language} {...USER_CONTENT}>
          {descriptionBlocks(job.description).map((block) =>
            block.kind === "list" ? (
              <ul key={block.line} className="list-disc space-y-1 ps-6">
                {block.lines.map(({ line, text }) => (
                  <li key={line}>{text}</li>
                ))}
              </ul>
            ) : (
              <p key={block.line} className="whitespace-pre-line">
                {block.lines.map(({ text }) => text).join("\n")}
              </p>
            ),
          )}
        </div>
      </section>
      {job.requirements.length > 0 ? (
        <section aria-labelledby="careers-requirements-title" className="grid max-w-prose gap-3">
          <h2 id="careers-requirements-title" className="text-xl font-semibold">
            {t("jobs.careers.requirements")}
          </h2>
          <ul className="list-disc space-y-2 ps-6">
            {job.requirements.map((requirement, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: The public API returns a read-only ordered list without IDs.
              <li key={`${index}:${requirement.name}`} className="break-words">
                <strong lang={job.language} {...USER_CONTENT}>
                  {requirement.name}
                </strong>
                {requirement.must_have ? (
                  <span className="text-muted-foreground ms-2 text-xs">{t("jobs.editor.criteria.mustHave")}</span>
                ) : null}
                {requirement.description ? (
                  <p lang={job.language} className="whitespace-pre-line" {...USER_CONTENT}>
                    {requirement.description}
                  </p>
                ) : null}
              </li>
            ))}
          </ul>
        </section>
      ) : null}
    </div>
  );
  if (!published) return <CareersChrome>{page}</CareersChrome>;
  return (
    <SiteShell
      standalone
      theme={published.theme}
      language={published.language}
      name={<span {...USER_CONTENT}>{published.display_name}</span>}
      headerEnd={<LocaleSwitcher />}
    >
      <div className="px-5 py-8 @lg:px-10 [&_h1]:font-[family-name:var(--career-heading)] [&_h2]:font-[family-name:var(--career-heading)]">
        {page}
      </div>
    </SiteShell>
  );
}

/** The app's own look for the public pages that no published site themes. */
export function CareersChrome({ children }: { children: ReactNode }) {
  return (
    <div className="bg-background text-foreground min-h-dvh">
      <header className="bg-card border-b">
        <div className="mx-auto flex max-w-4xl items-center justify-end gap-2 px-4 py-2 sm:px-6">
          <LocaleSwitcher />
          <ThemeToggle />
        </div>
      </header>
      <div className="mx-auto max-w-4xl px-4 py-8 sm:px-6 sm:py-12">{children}</div>
    </div>
  );
}

function JobMetadata({ job }: { job: PublicJobSummary }) {
  const labels = useJobLabels();
  const salary = labels.salary(job.salary);
  const countries = useQuery(careersCountriesQueryOptions());
  const pack = countries.data?.find(({ code }) => code === job.location.country_code)?.pack_id;
  return (
    <div className="text-muted-foreground flex flex-wrap items-baseline gap-x-4 gap-y-1 text-sm">
      <span className="break-words" {...USER_CONTENT}>
        {job.business_unit.display_name}
      </span>
      {job.department && <span>{job.department}</span>}
      <JobLocation location={job.location} testId={`careers-location-${job.id}`} />
      <span>{labels.workplaceType(job.workplace_type)}</span>
      {job.contract_type && !countries.isPending ? (
        <span data-testid="careers-contract-type">
          {labels.contractType(pack ?? "", job.contract_type.id, job.contract_type.label)}
        </span>
      ) : null}
      {salary ? (
        <span className="text-foreground tabular-nums" data-testid="careers-job-pay">
          {salary}
        </span>
      ) : null}
    </div>
  );
}

export function CareersStatus({ query }: { query: UseQueryResult }) {
  const { t } = useTranslation();
  const loading = query.isFetching || query.isPending;
  const missing = !loading && isApiError(query.error) && query.error.status === 404;
  usePageHead(missing ? undefined : "keep");
  useServerPageTakeover(!loading);
  if (loading) {
    return <QueryLoading testId="careers-loading" label={t("jobs.careers.loading")} />;
  }
  if (missing) {
    return (
      <div className="bg-card grid gap-2 shadow-card rounded-xl border p-5 sm:p-6">
        <h1 className="text-2xl font-semibold" data-testid="careers-not-found">
          {t("jobs.careers.notFoundTitle")}
        </h1>
        <p className="text-muted-foreground">{t("jobs.careers.notFoundDescription")}</p>
      </div>
    );
  }
  return (
    <QueryError
      error={query.error}
      testId="careers-error"
      message={t("jobs.careers.loadFailed")}
      retryLabel={t("jobs.retry")}
      onRetry={() => void query.refetch()}
    />
  );
}

type DescriptionBlock = {
  kind: "paragraph" | "list";
  line: number;
  lines: { line: number; text: string }[];
};

/** Blank lines end a paragraph or list; "- " starts a list item. React renders each line as text. */
function descriptionBlocks(description: string): DescriptionBlock[] {
  const blocks: DescriptionBlock[] = [];
  let current: DescriptionBlock | undefined;
  for (const [line, text] of normalizeLineEndings(description).split("\n").entries()) {
    if (text.trim() === "") {
      current = undefined;
      continue;
    }
    const kind = text.startsWith("- ") ? "list" : "paragraph";
    if (current?.kind !== kind) {
      current = { kind, line, lines: [] };
      blocks.push(current);
    }
    current.lines.push({ line, text: kind === "list" ? text.slice(2) : text });
  }
  return blocks;
}
