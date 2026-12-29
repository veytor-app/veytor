/**
 * What staff and candidates are told about an export (career site spec §5.7, P16), and whose data a
 * completion dialog is about. The API, the accounts and the sign-ins are real. A partial export is
 * the real answer with its completeness members replaced: producing one takes confirmed
 * submissions under an address the candidate no longer holds.
 */

import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { openCandidate } from "./support/open-candidate";
import { answerTo, apiUrl, signInToPortal } from "./support/portal";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

const partial: Pick<Schema["CandidateExport"], "status" | "offers_status" | "omitted"> = {
  status: "partial",
  offers_status: "complete",
  omitted: [{ section: "application_submissions", count: 2, reason: "confirmed_under_previous_address" }],
};

/** Answers with the real response, its JSON changed by `change`. */
async function rewrite<Body>(page: Page, url: string | RegExp, change: (body: Body) => Body) {
  await page.route(url, async (route) => {
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    await route.fulfill({ response, json: change(await response.json()) });
  });
}

test("staff see whose export they complete, and that it left records out", async ({ app, page, account }) => {
  await useOwnClientAddress(page);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const name = `Export ${randomUUID().slice(0, 8)}`;
    const unit = await owner.createUnit(name);
    const id = await owner.createCandidate(unit, {
      fullName: "Grace Exported",
      email: uniqueEmail(account, "export-gap"),
      locale: app.locale,
    });
    await app.signIn();
    const recorded = await page.request.post(`/v1/business-units/${unit}/candidates/${id}/privacy-requests`, {
      headers: { Origin: app.monitor.appOrigin },
      data: {
        kind: "export",
        received_on: new Date().toISOString().slice(0, 10),
        received_via: "phone_call",
        identity_checked: true,
      },
    });
    expect(recorded.status()).toBe(201);
    const entry: Schema["RequestEntry"] = await recorded.json();
    const exportUrl = apiUrl(app, `v1/business-units/${unit}/candidates/${id}/export`);
    await rewrite<Schema["CandidateExport"]>(page, exportUrl, (file) => ({ ...file, ...partial }));
    // The register and the candidate page read the completeness from the request.
    await rewrite<{ items: Schema["RequestEntry"][] }>(page, /\/privacy-requests(\?[^/]*)?$/, (list) => ({
      ...list,
      items: list.items?.map((item) =>
        item.id === entry.id && item.status === "completed" ? { ...item, completeness: "partial" } : item,
      ),
    }));

    await openCandidate(page, app, unit, name, id);
    await page.getByTestId("request-complete").click();
    await expect(page.getByTestId("request-complete-name")).toHaveText("Grace Exported");
    await expect(page.getByTestId("request-complete-reference")).toHaveText(entry.id);
    await page.screenshot({ path: test.info().outputPath("export-dialog.png"), animations: "disabled" });

    expect(await answerTo(page, "POST", exportUrl, () => page.getByTestId("request-complete-confirm").click())).toBe(
      200,
    );
    const result = page.getByTestId("request-completion-result");
    await expect(result.getByTestId("export-incomplete")).toHaveText(
      `${app.t("privacy.incomplete.staff.counted_other", { count: "2" })} ${app.t("privacy.incomplete.staff.rest")}`,
    );
    const uncounted = `${app.t("privacy.incomplete.staff.uncounted")} ${app.t("privacy.incomplete.staff.rest")}`;
    await expect(page.getByTestId(`candidate-request-${entry.id}`).getByTestId("export-incomplete")).toHaveText(
      uncounted,
    );
    await page.screenshot({ path: test.info().outputPath("export-incomplete.png"), animations: "disabled" });

    await app.open("/settings/privacy");
    await expect(page.getByTestId(`privacy-register-row-${entry.id}`).getByTestId("export-incomplete")).toHaveText(
      uncounted,
    );
    await page.screenshot({ path: test.info().outputPath("register-incomplete.png"), animations: "disabled" });
  } finally {
    await owner.dispose();
  }
});

test("a candidate is told what their download left out", async ({ app, page, account }) => {
  test.setTimeout(180_000);
  await useOwnClientAddress(page);
  const requestId = randomUUID();
  const others = [randomUUID(), randomUUID()] as const;
  const completed = (id: string, completeness: "partial" | "complete" | null) => ({
    id,
    kind: "export" as const,
    status: "completed" as const,
    received_via: "portal" as const,
    completeness,
    created_at: new Date().toISOString(),
    completed_at: new Date().toISOString(),
    due_at: new Date().toISOString(),
    has_response: false,
  });
  await rewrite<Schema["PortalMe"]>(page, apiUrl(app, "v1/portal/me"), (me) => ({
    ...me,
    requests: [completed(requestId, "partial"), completed(others[0], "complete"), completed(others[1], null)],
  }));
  const exportUrl = apiUrl(app, "v1/portal/export");
  let gap: typeof partial = partial;
  await rewrite<Schema["CandidateExport"]>(page, exportUrl, (file) => ({ ...file, ...gap }));
  await signInToPortal(app, account);

  const uncounted = `${app.t("privacy.incomplete.candidate.uncounted")} ${app.t("privacy.incomplete.candidate.rest")}`;
  await expect(page.getByTestId(`privacy-request-${requestId}`).getByTestId("export-incomplete")).toHaveText(uncounted);
  for (const id of others) {
    await expect(page.getByTestId(`privacy-request-${id}`)).toBeVisible();
    await expect(page.getByTestId(`privacy-request-${id}`).getByTestId("export-incomplete")).toHaveCount(0);
  }
  const download = async () => {
    expect(await answerTo(page, "GET", exportUrl, () => page.getByTestId("privacy-export-download").click())).toBe(200);
  };
  const done = page.getByTestId("privacy-export-done");
  const note = done.getByTestId("export-incomplete");
  const counted = app.t("privacy.incomplete.candidate.counted_other", { count: "2" });
  const offers = app.t("privacy.incomplete.candidate.offers");
  const rest = app.t("privacy.incomplete.candidate.rest");
  await download();
  await expect(note).toHaveText(`${counted} ${rest}`);
  await page.screenshot({ path: test.info().outputPath("portal-incomplete.png"), animations: "disabled" });

  // Withheld offers get no number.
  gap = { status: "partial", offers_status: "partial", omitted: [] };
  await download();
  await expect(note).toHaveText(`${app.t("privacy.incomplete.candidate.uncounted")} ${offers} ${rest}`);
  await expect(note).not.toContainText(/\d/);

  // Both: the offers stay outside the count.
  gap = { ...partial, offers_status: "partial" };
  await download();
  await expect(note).toHaveText(`${counted} ${offers} ${rest}`);

  gap = { status: "complete", offers_status: "complete", omitted: [] };
  await download();
  await expect(done).toBeVisible();
  await expect(note).toHaveCount(0);
});
