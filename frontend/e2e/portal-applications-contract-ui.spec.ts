// "Your applications" in the privacy portal (spec §7.10, §9 S6 AC 4), against typed fixtures.

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { chooseLocale } from "./support/locale";
import { type AppLocale, translate } from "./support/locale-bundles";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const slug = "northstar";
const ids = {
  scored: "11111111-1111-4111-8111-111111111111",
  plain: "22222222-2222-4222-8222-222222222222",
  audit: "33333333-3333-4333-8333-333333333333",
  request: "44444444-4444-4444-8444-444444444444",
};
const at = "2026-01-02T09:00:00Z";
const markup = '<img src="x" alt="injected"> Rust services';

const plain: Schema["PortalApplication"] = {
  id: ids.plain,
  job: { title: "Data Engineer" },
  business_unit_name: "Engineering",
  created_at: at,
  evaluation: null,
};

const scored: Schema["PortalApplication"] = {
  id: ids.scored,
  job: { title: "Platform Engineer" },
  business_unit_name: "Engineering",
  created_at: at,
  evaluation: {
    ai_audit_entry_id: ids.audit,
    evaluated_at: at,
    criteria: [
      {
        name: "Rust",
        dimension: "skill_relevance",
        polarity: "supporting",
        statement: "You built <b>services</b> in Rust.",
        quote: markup,
      },
      {
        name: "Team leadership",
        dimension: "experience_relevance",
        polarity: "unverified",
        statement: "You led a team.",
        quote: null,
      },
    ],
    human_review: null,
  },
};

const complete: Schema["PortalApplicationList"] = { items: [scored, plain], status: "complete", omitted: [] };

function overview(locale: AppLocale, signedInWith: "email_link" | "phone_code", enrolled = true): Schema["PortalMe"] {
  const notice = { version: 1, sha256: "a".repeat(64), text: "Fixture notice." };
  const none = { status: "none" } as const;
  const link = signedInWith === "email_link";
  return {
    session_reference: "fixture-session",
    signed_in_with: signedInWith,
    can_grant_consent: link,
    // An unenrolled phone is not told who the candidate is.
    candidate: enrolled ? { full_name: "Example Candidate", email: "candidate@example.test", locale } : null,
    consents: { ai_scoring: none, interview_recording: none, talent_pool: none },
    controller: { organization_name: "Northstar", business_unit_name: "Engineering", country_code: "US" },
    notices: { privacy: notice, ai_scoring: notice, interview_recording: notice, talent_pool: notice },
    profile: {
      response_days: { export: 15, erasure: 15, review: 15 },
      retention_until: link ? "2028-01-01T09:00:00Z" : null,
    },
    requests: [],
    ai_evaluations: link ? [] : null,
  };
}

type Options = {
  signedInWith?: "email_link" | "phone_code";
  list?: () => Schema["PortalApplicationList"] | null;
  scoring?: Schema["PortalConsentState"];
  requests?: Schema["PortalPrivacyRequest"][];
  enrolled?: boolean;
};

/** Every `/v1` call is answered here; a `null` list answers `500`. */
async function openPortal(
  page: Page,
  baseURL: string | undefined,
  appLocale: AppLocale,
  { signedInWith = "email_link", list = () => complete, scoring, requests = [], enrolled }: Options = {},
) {
  const record = { organizationSlug: slug, organizationName: "Northstar", businessUnitName: "Engineering" };
  await page.context().addCookies([
    {
      name: "talvoro_portal_org",
      value: encodeURIComponent(JSON.stringify(record)),
      domain: new URL(baseURL ?? "").hostname,
      path: "/privacy",
    },
  ]);
  await page.route(
    ({ pathname }) => pathname.startsWith("/v1/"),
    (route) => route.fulfill({ status: 404, json: {} }),
  );
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/me",
    (route) => {
      const me = { ...overview(appLocale, signedInWith, enrolled), requests };
      return route.fulfill({ json: scoring ? { ...me, consents: { ...me.consents, ai_scoring: scoring } } : me });
    },
  );
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/application-submissions",
    (route) => route.fulfill({ json: { items: [], linked_submission_id: null } }),
  );
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/applications",
    (route) => {
      const body = list();
      // The documented refusal: the record is locked, or there are too many portal requests.
      return body ? route.fulfill({ json: body }) : route.fulfill({ status: 503, json: {} });
    },
  );
  await page.goto(`/privacy/${slug}`);
  await expect(page.getByTestId("privacy-portal")).toBeVisible();
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
}

scenario("shows each application and its criteria as text", async ({ page, baseURL, appLocale }, testInfo) => {
  await openPortal(page, baseURL, appLocale);
  const evaluation = page.getByTestId(`privacy-application-evaluation-${ids.scored}`);
  await expect(page.getByTestId(`privacy-application-${ids.plain}`)).toContainText("Data Engineer");
  await expect(page.getByTestId(`privacy-application-evaluation-${ids.plain}`)).toHaveCount(0);
  await expect(page.getByTestId(`privacy-criterion-quote-${ids.scored}-0`)).toHaveText(markup);
  await expect(page.getByTestId(`privacy-criterion-${ids.scored}-0`)).toContainText("<b>services</b>");
  await expect(evaluation.locator("img, b")).toHaveCount(0);
  await expect(page.getByTestId(`privacy-criterion-${ids.scored}-1`)).toContainText(
    translate(appLocale, "privacy.applications.polarities.unverified"),
  );
  await expect(page.getByTestId(`privacy-criterion-quote-${ids.scored}-1`)).toHaveCount(0);
  await expect(page.getByTestId("privacy-applications-partial")).toHaveCount(0);

  const section = page.getByTestId("privacy-applications");
  for (const width of [1440, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(section).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await section.screenshot({ path: testInfo.outputPath(`applications-${width}.png`), animations: "disabled" });
  }
});

scenario("files a human review and shows its status", async ({ page, baseURL, appLocale }) => {
  let filed: Schema["CreateReviewRequest"] | undefined;
  await openPortal(page, baseURL, appLocale, {
    list: () =>
      filed && scored.evaluation
        ? {
            ...complete,
            items: [
              {
                ...scored,
                evaluation: { ...scored.evaluation, human_review: { request_id: ids.request, status: "open" } },
              },
            ],
          }
        : complete,
  });
  const entry: Schema["RequestEntry"] = {
    id: ids.request,
    business_unit_id: ids.plain,
    candidate_id: ids.scored,
    kind: "human_review",
    status: "open",
    requested_by: "candidate",
    created_at: at,
    due_at: "2026-02-01T09:00:00Z",
    overdue: false,
    ai_audit_entry_id: ids.audit,
  };
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/requests",
    (route) => {
      filed = route.request().postDataJSON() as Schema["CreateReviewRequest"];
      return route.fulfill({ status: 201, json: entry });
    },
  );
  await page.route(
    ({ pathname }) => pathname === `/v1/portal/requests/${ids.request}`,
    (route) => route.fulfill({ json: entry }),
  );

  await page.getByTestId(`privacy-application-review-${ids.scored}`).click();
  await expect(page.getByTestId("field-review-evaluation")).toContainText(
    translate(appLocale, "privacy.review.applicationEvaluation"),
  );
  await page.getByTestId("field-review-message").fill("Please look again.");
  await page.getByTestId("privacy-review-submit").click();
  await expect(page).toHaveURL(new RegExp(`/requests/${ids.request}`));
  expect(filed?.ai_audit_entry_id).toBe(ids.audit);
  expect(filed?.kind).toBe("human_review");

  await page.goBack();
  await page.goto(`/privacy/${slug}`);
  await expect(page.getByTestId(`privacy-application-review-status-${ids.scored}`)).toHaveAttribute(
    "data-status",
    "open",
  );
  await expect(page.getByTestId(`privacy-application-review-${ids.scored}`)).toHaveCount(0);
});

scenario("does not say that nothing was saved after a lost response", async ({ page, baseURL, appLocale }) => {
  await openPortal(page, baseURL, appLocale);
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/requests",
    (route) => route.abort(),
  );
  await page.getByTestId(`privacy-application-review-${ids.scored}`).click();
  await page.getByTestId("field-review-message").fill("Please look again.");
  await page.getByTestId("privacy-review-submit").click();
  await expect(page.getByTestId("privacy-review-error")).toHaveText(translate(appLocale, "privacy.review.unconfirmed"));
});

for (const [name, omitted, notices] of [
  [
    "says that an evaluation was left out",
    [{ section: "application_fit_evaluations", count: 1, reason: "confirmed_under_previous_address" }],
    1,
  ],
  ["shows no notice when nothing is listed as left out", [], 0],
] as const) {
  scenario(name, async ({ page, baseURL, appLocale }) => {
    await openPortal(page, baseURL, appLocale, {
      list: () => ({ items: [plain], status: "partial", omitted: [...omitted] }),
    });
    await expect(page.getByTestId(`privacy-application-${ids.plain}`)).toBeVisible();
    await expect(page.getByTestId("privacy-applications-partial")).toHaveCount(notices);
    await expect(page.getByTestId(`privacy-application-evaluation-${ids.plain}`)).toHaveCount(0);
  });
}

scenario("lists applications alone in an enrolled phone session", async ({ page, baseURL, appLocale }) => {
  await openPortal(page, baseURL, appLocale, {
    signedInWith: "phone_code",
    list: () => ({ items: [plain], status: "complete", omitted: [] }),
  });
  await expect(page.getByTestId(`privacy-application-${ids.plain}`)).toContainText("Data Engineer");
  await expect(page.getByTestId(/^privacy-application-(evaluation|review)-/)).toHaveCount(0);
});

scenario("shows an enrolled phone session with no application the empty list", async ({ page, baseURL, appLocale }) => {
  await openPortal(page, baseURL, appLocale, {
    signedInWith: "phone_code",
    list: () => ({ items: [], status: "complete", omitted: [] }),
  });
  await expect(page.getByTestId("privacy-applications-empty")).toHaveText(
    translate(appLocale, "privacy.applications.empty"),
  );
});

scenario("sends an unenrolled phone session to the email link", async ({ page, baseURL, appLocale }) => {
  await openPortal(page, baseURL, appLocale, {
    signedInWith: "phone_code",
    enrolled: false,
    list: () => ({ items: [], status: "complete", omitted: [] }),
  });
  await expect(page.getByTestId("privacy-applications-phone")).toHaveText(
    translate(appLocale, "privacy.applications.signInByEmail"),
  );
});

scenario("keeps the applications when a withdrawal was never sent", async ({ page, baseURL, appLocale }) => {
  await openPortal(page, baseURL, appLocale, { scoring: { status: "active", since: at } });
  const evaluation = page.getByTestId(`privacy-application-evaluation-${ids.scored}`);
  await expect(evaluation).toBeVisible();
  await page.context().setOffline(true);
  await page.getByTestId("consent-withdraw-ai_scoring").click();
  await expect(page.getByTestId("consent-error-ai_scoring")).toContainText(translate(appLocale, "errors.notSent"));
  await expect(evaluation).toBeVisible();
  await page.context().setOffline(false);
});

scenario(
  "offers no decision after a lost answer until the overview is read again",
  async ({ page, baseURL, appLocale }) => {
    await openPortal(page, baseURL, appLocale);
    let grants = 0;
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(
      ({ pathname }) => pathname === "/v1/portal/me",
      async (route) => {
        if (grants === 0) return route.fallback();
        await held;
        const me = overview(appLocale, "email_link");
        const consents = { ...me.consents, ai_scoring: { status: "withdrawn", since: at } };
        return route.fulfill({ json: { ...me, consents } });
      },
    );
    await page.route(
      ({ pathname }) => pathname === "/v1/portal/consents/ai_scoring",
      (route) => {
        grants += 1;
        const problem = { type: "urn:talvoro:problem:outcome-unknown", title: "Outcome unknown", status: 503 };
        return route.fulfill({ status: 503, contentType: "application/problem+json", body: JSON.stringify(problem) });
      },
    );
    const card = page.getByTestId("consent-card-ai_scoring");
    const grant = card.getByTestId("consent-grant-ai_scoring");
    await grant.click();
    await expect(page.getByTestId("consent-error-ai_scoring")).toContainText(
      translate(appLocale, "privacy.consents.unconfirmed"),
    );
    await expect(grant).toBeDisabled();
    release();
    // The read does not show the grant, which may still be on its way.
    await expect(grant).toBeEnabled();
    await expect(card).toHaveAttribute("data-status", "unconfirmed");
    expect(grants).toBe(1);
  },
);

scenario("drops the lost answer once a read shows the withdrawal", async ({ page, baseURL, appLocale }) => {
  await openPortal(page, baseURL, appLocale);
  let status: "active" | "withdrawn" = "active";
  let release = () => {};
  let held = Promise.resolve();
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/me",
    async (route) => {
      await held;
      const me = overview(appLocale, "email_link");
      return route.fulfill({ json: { ...me, consents: { ...me.consents, ai_scoring: { status, since: at } } } });
    },
  );
  // Stored, and its answer is lost.
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/consents/ai_scoring",
    (route) => {
      status = "withdrawn";
      held = new Promise<void>((resolve) => {
        release = resolve;
      });
      return route.abort("connectionclosed");
    },
  );
  await page.reload();
  const card = page.getByTestId("consent-card-ai_scoring");
  const error = page.getByTestId("consent-error-ai_scoring");
  await card.getByTestId("consent-withdraw-ai_scoring").click();
  await expect(error).toContainText(translate(appLocale, "privacy.consents.unconfirmed"));

  release();
  await expect(card).toHaveAttribute("data-status", "withdrawn");
  await expect(error).toHaveCount(0);

  // Another session grants again. The next withdrawal is never sent, and the card says that.
  status = "active";
  await page.context().setOffline(true);
  await page.context().setOffline(false);
  await expect(card).toHaveAttribute("data-status", "active");
  await page.context().setOffline(true);
  await card.getByTestId("consent-withdraw-ai_scoring").click();
  await expect(error).toContainText(translate(appLocale, "errors.notSent"));
  await page.context().setOffline(false);
});

scenario("keeps a failed read inside its section", async ({ page, baseURL, appLocale }) => {
  let failing = true;
  await openPortal(page, baseURL, appLocale, { list: () => (failing ? null : complete) });
  await expect(page.getByTestId("privacy-applications-error")).toBeVisible();
  await expect(page.getByTestId("privacy-consents")).toBeVisible();
  await expect(page.getByTestId("privacy-requests")).toBeVisible();
  failing = false;
  await page.getByTestId("privacy-applications-error-retry").click();
  await expect(page.getByTestId(`privacy-application-${ids.scored}`)).toBeVisible();
});

for (const [name, replyLost, readFails] of [
  ["removes the evaluation when AI scoring consent is withdrawn", false, false],
  ["removes the evaluation when the reply to a withdrawal is lost", true, false],
  ["removes the evaluation when the read after a withdrawal fails", false, true],
] as const) {
  scenario(name, async ({ page, baseURL, appLocale }) => {
    let withdrawn = false;
    const hidden: Schema["PortalApplicationList"] = { ...complete, items: [{ ...scored, evaluation: null }, plain] };
    await openPortal(page, baseURL, appLocale, {
      scoring: { status: "active", since: at },
      list: () => {
        if (!withdrawn) return complete;
        return readFails ? null : hidden;
      },
    });
    await page.route(
      ({ pathname }) => pathname === "/v1/portal/consents/ai_scoring",
      (route) => {
        withdrawn = true;
        const result: Schema["ConsentDecisionResult"] = { purpose: "ai_scoring", status: "withdrawn", since: at };
        return replyLost ? route.abort() : route.fulfill({ json: result });
      },
    );
    const evaluation = page.getByTestId(`privacy-application-evaluation-${ids.scored}`);
    await expect(evaluation).toBeVisible();

    await page.getByTestId("consent-withdraw-ai_scoring").click();

    await expect(
      page.getByTestId(readFails ? "privacy-applications-error" : `privacy-application-${ids.scored}`),
    ).toBeVisible();
    await expect(evaluation).toHaveCount(0);
    await expect(page.getByTestId(`privacy-application-review-${ids.scored}`)).toHaveCount(0);
  });
}

for (const replyLost of [false, true]) {
  const name = replyLost ? "whose reply is lost" : "that is scheduled";
  scenario(`removes the evaluation after an erasure ${name}`, async ({ page, baseURL, appLocale }) => {
    let erasing = false;
    const hidden: Schema["PortalApplicationList"] = { ...complete, items: [{ ...scored, evaluation: null }, plain] };
    await openPortal(page, baseURL, appLocale, {
      list: () => (erasing ? hidden : complete),
      requests: [
        {
          id: ids.request,
          kind: "erasure",
          status: "awaiting_identity_check",
          received_via: "letter",
          created_at: at,
          due_at: at,
        },
      ],
    });
    await page.route(
      ({ pathname }) => pathname === `/v1/portal/requests/${ids.request}/confirm`,
      (route) => {
        erasing = true;
        const receipt: Schema["ErasureBody"] = {
          request_id: ids.request,
          status: "scheduled",
          execute_after: "2028-01-01T09:00:00Z",
          notice: "Fixture notice.",
        };
        return replyLost ? route.abort() : route.fulfill({ json: receipt });
      },
    );
    const evaluation = page.getByTestId(`privacy-application-evaluation-${ids.scored}`);
    await expect(evaluation).toBeVisible();

    await page.getByTestId(`privacy-confirm-${ids.request}`).click();
    await page.getByTestId("privacy-confirm-erase").click();

    await expect(page.getByTestId(`privacy-application-${ids.scored}`)).toBeVisible();
    await expect(evaluation).toHaveCount(0);
  });
}
