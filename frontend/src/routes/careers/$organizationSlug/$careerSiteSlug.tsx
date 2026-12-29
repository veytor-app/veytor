import { useEffect } from "react";

import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { createFileRoute, useLocation } from "@tanstack/react-router";

import { z } from "zod";

import { RolesBoard, SiteRenderer } from "@/components/career-site/site-renderer";
import { CareersStatus } from "@/components/jobs/careers-pages";
import type { components } from "@/lib/api-types.gen";
import { headEntries, namedPageHead } from "@/lib/careers/page-head";
import { pageHead } from "@/lib/careers/server-page";
import { usePageHead, useServerPageTakeover } from "@/lib/careers/use-careers-page";
import { careersQueryOptions, publicCareerSite, usePublishedData } from "@/lib/jobs/careers";

export const Route = createFileRoute("/careers/$organizationSlug/$careerSiteSlug")({
  validateSearch: z.object({
    country: z.string().optional().catch(undefined),
    department: z.string().optional().catch(undefined),
    q: z.string().optional().catch(undefined),
    workplace: z.enum(["remote", "hybrid", "onsite"]).optional().catch(undefined),
  }),
  head: ({ match }) => headEntries(pageHead(match.pathname)),
  component: PublicSite,
});

function PublicSite() {
  const { organizationSlug, careerSiteSlug } = Route.useParams();
  const site = useQuery(publicCareerSite(organizationSlug, careerSiteSlug));
  const page = usePublishedData(site);
  const language = page?.language;
  useEffect(() => {
    if (!language) return;
    const previous = document.documentElement.lang;
    document.documentElement.lang = language;
    return () => {
      document.documentElement.lang = previous;
    };
  }, [language]);
  const hero = page?.blocks.find((block) => block.type === "hero");
  const logo = page?.theme.logo_url;
  usePageHead(
    page
      ? {
          ...namedPageHead(page.display_name, hero?.subheadline),
          image: logo ?? undefined,
          canonical: `${window.location.origin}/careers/${organizationSlug}/${careerSiteSlug}`,
        }
      : "keep",
  );
  // A page with a list of roles takes over from the server's page when that list is there.
  useServerPageTakeover(Boolean(page && !page.blocks.some((block) => block.type === "open_roles_board")));
  // A background refetch keeps the page, with its scroll position and open questions.
  if (!page)
    return (
      <div className="mx-auto max-w-4xl p-6">
        <CareersStatus query={site} />
      </div>
    );
  return (
    <SiteRenderer
      standalone
      blocks={page.blocks}
      theme={page.theme}
      language={page.language}
      name={page.display_name}
      talentPoolHref={`/careers/${encodeURIComponent(organizationSlug)}/${encodeURIComponent(careerSiteSlug)}/talent-pool`}
      roles={(filters) => (
        <PublicRoles
          key={careerSiteSlug}
          organizationSlug={organizationSlug}
          slug={careerSiteSlug}
          filters={filters}
          language={page.language}
        />
      )}
    />
  );
}

function PublicRoles({
  organizationSlug,
  slug,
  filters,
  language,
}: {
  organizationSlug: string;
  slug: string;
  filters: components["schemas"]["CareerSiteRoleFilters"];
  language: components["schemas"]["JobLanguageName"];
}) {
  const search = Route.useSearch();
  const navigate = Route.useNavigate();
  const country = filters.country ? (search.country ?? "") : "";
  const department = filters.department ? (search.department ?? "") : "";
  const query = useQuery({
    ...careersQueryOptions(organizationSlug, slug, country || undefined, department || undefined),
    placeholderData: keepPreviousData,
  });
  const roles = usePublishedData(query);
  useServerPageTakeover(Boolean(roles));
  // Both from one source, so the box never pairs a new history position with the previous search.
  const address = useLocation({
    // This search is not validated yet, so `?q=2024` arrives as a number: take text only.
    select: ({ search: { q }, state }) => ({ q: typeof q === "string" ? q : "", historyIndex: state.__TSR_index }),
    structuralSharing: true,
  });
  return (
    <RolesBoard
      jobs={query.data?.items ?? []}
      facets={query.data?.facets ?? { countries: [], departments: [] }}
      filters={filters}
      country={country}
      department={department}
      onCountry={(value) => void navigate({ search: (previous) => ({ ...previous, country: value || undefined }) })}
      onDepartment={(value) =>
        void navigate({ search: (previous) => ({ ...previous, department: value || undefined }) })
      }
      search={address.q}
      historyIndex={address.historyIndex}
      onSearch={(value) =>
        void navigate({
          search: (previous) => ({ ...previous, q: value || undefined }),
          replace: true,
          resetScroll: false,
        })
      }
      workplaceType={search.workplace ?? ""}
      onWorkplaceType={(value) =>
        void navigate({
          search: (previous) => ({
            ...previous,
            workplace: (value || undefined) as typeof search.workplace,
          }),
          resetScroll: false,
        })
      }
      organizationSlug={organizationSlug}
      preview={false}
      language={language}
    >
      {!roles || query.isPlaceholderData ? <CareersStatus query={query} /> : undefined}
    </RolesBoard>
  );
}
