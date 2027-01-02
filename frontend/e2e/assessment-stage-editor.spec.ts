// The stage editor when the assessment templates cannot be read. The HTTP responses are synthetic.

import { expect, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";

type Schema = components["schemas"];

const unit = ids.businessUnit;
const saved = {
  id: "10000000-0000-4000-8000-000000000021",
  type: "send_assessment" as const,
  template_id: "10000000-0000-4000-8000-000000000022",
  expires_in_days: 14,
};

test("a saved assessment survives a failed template read, a retry and a save", async ({ page }) => {
  const me: Schema["Me"] = {
    business_units: [
      {
        id: unit,
        name: "Engineering",
        archived: false,
        country_code: "US",
        currency_code: "USD",
        distance_unit: "mi",
        is_external_client: false,
      },
    ],
    organization: { id: unit, name: "Example", slug: "example" },
    edition: "community",
    enterprise_modules: [],
    permissions: {
      organization: ["organization.read"],
      business_units: {
        [unit]: ["applications.read", "applications.manage", "jobs.read", "jobs.manage", "assessments.manage"],
      },
    },
    user: {
      id: "10000000-0000-4000-8000-000000000011",
      org_role: "owner",
      display_name: "Example Recruiter",
      email: "recruiter@example.test",
    },
  };
  let failTemplates = true;
  let written: Schema["UpdatePipelineStage"] | undefined;
  await page.route("**/v1/**", (route) => route.fulfill({ status: 404, json: { status: 404 } }));
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  const fetch = pipelineFixture();
  await installPipelineFixture(page, async (request) => {
    const { pathname } = new URL(request.url);
    const method = request.method;
    if (method === "PATCH" && pathname.endsWith(`/stages/${ids.screening}`)) {
      written = await request.json();
      return Response.json({});
    }
    const response = await fetch(request);
    if (method !== "GET" || !pathname.endsWith("/stages")) return response;
    const stages: Schema["PipelineStages"] = await response.json();
    return Response.json({
      items: stages.items.map((stage) =>
        stage.id === ids.screening ? { ...stage, entry_automations: [saved] } : stage,
      ),
    });
  });
  await page.route("**/assessment-templates?*", (route) =>
    failTemplates
      ? route.fulfill({ status: 500, json: { status: 500 } })
      : route.fulfill({
          json: {
            items: [
              {
                id: saved.template_id,
                title: "Synthetic assessment",
                kind: "technical",
                questions: [],
                archived_at: null,
                time_limit_minutes: 20,
              },
            ],
            next_cursor: null,
          },
        }),
  );
  const locale = test.info().project.name.startsWith("pt-BR") ? "pt-BR" : "en-US";
  await page.addInitScript((value) => localStorage.setItem("veytor.locale", value), locale);
  await page.goto(`/jobs/${ids.job}/pipeline/settings`);
  await page.getByTestId(`pipeline-stage-automation-${ids.screening}`).click();

  await expect(page.getByTestId("assessment-templates-error")).toBeVisible();
  await expect(page.getByTestId("pipeline-automation-save")).toBeDisabled();
  failTemplates = false;
  await page.getByTestId("assessment-templates-error-retry").click();
  await expect(page.getByTestId("assessment-expiry")).toHaveValue("14");
  await page.getByTestId("pipeline-automation-save").click();
  await expect.poll(() => written?.entry_automations).toEqual([saved]);
});
