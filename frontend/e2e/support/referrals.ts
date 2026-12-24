// Synthetic referral link HTTP responses for the referrals page and open job tests.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];

function id(number: number): string {
  return `40000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

export const referralFixtureIds = {
  businessUnit: id(1),
  openJob: id(2),
  closedJob: id(3),
  openLink: id(4),
  closedLink: id(5),
  organizationSlug: "northstar",
};

const ids = referralFixtureIds;
const unitPath = `/v1/business-units/${ids.businessUnit}`;
const listPath = `${unitPath}/referral-links`;
const linkPath = (job: string) => `${unitPath}/jobs/${job}/referral-links`;
const at = "2026-01-01T09:00:00Z";

function jobUrl(job: string, code: string): string {
  return `https://example.test/careers/${ids.organizationSlug}/jobs/${job}?ref=${code}`;
}

const openUrl = jobUrl(ids.openJob, "Fixture0000000000Open1");
const closedUrl = jobUrl(ids.closedJob, "Fixture00000000Closed1");

const openLink: Schema["ReferralLinkItem"] = {
  id: ids.openLink,
  job: { id: ids.openJob, title: "Product Designer", status: "open" },
  url: openUrl,
  applications: 2,
};

const closedLink: Schema["ReferralLinkItem"] = {
  id: ids.closedLink,
  job: { id: ids.closedJob, title: "Support Specialist", status: "closed" },
  url: closedUrl,
  applications: 0,
};

export type ReferralFixtureOptions = {
  /** Whether the caller already has a link to the open job. Without it, the list starts with the closed job's. */
  linked?: boolean;
};

function problem(status: number, type: string): Response {
  return Response.json(
    { type: `https://example.test/problems/${type}`, title: type, status },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

export function referralFixture({ linked = false }: ReferralFixtureOptions = {}) {
  let hasOpenLink = linked;

  return async (request: Request): Promise<Response> => {
    const { pathname } = new URL(request.url);
    switch (`${request.method} ${pathname}`) {
      case `GET ${listPath}`:
        return Response.json({
          items: hasOpenLink ? [openLink, closedLink] : [closedLink],
          next_cursor: null,
        } satisfies Schema["ReferralLinkList"]);
      case `POST ${linkPath(ids.openJob)}`: {
        const status = hasOpenLink ? 200 : 201;
        hasOpenLink = true;
        return Response.json(
          { id: ids.openLink, job_id: ids.openJob, url: openUrl, created_at: at } satisfies Schema["ReferralLink"],
          { status },
        );
      }
      case `POST ${linkPath(ids.closedJob)}`:
        return problem(409, "job-state-conflict");
      default:
        return problem(404, "not-found");
    }
  };
}

/** Intercept the fixture's referral link requests. */
export async function useReferralFixture(page: Page, options?: ReferralFixtureOptions) {
  const fetchReferral = referralFixture(options);
  const paths = [listPath, linkPath(ids.openJob), linkPath(ids.closedJob)];
  await page.route(
    ({ pathname }) => paths.includes(pathname),
    async (route) => {
      const request = route.request();
      const response = await fetchReferral(new Request(request.url(), { method: request.method() }));
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
}
