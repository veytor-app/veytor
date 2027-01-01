import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { holdRequest } from "./support/held-request";
import { chooseLocale } from "./support/locale";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomInt, randomUUID } from "node:crypto";

test("source prospects, explain substitutions and activate a sequence", async ({
  app,
  page,
  account,
  appLocale,
  appTheme,
}) => {
  test.setTimeout(180000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  const byId = (id: string) => page.getByTestId(`sourcing-${id}`);
  const click = (id: string) => byId(id).click();
  const fill = (id: string, value: string) => byId(id).fill(value);
  const choose = async (id: string, value: string) => {
    await click(id);
    await click(`${id}-${value}`);
  };
  type Schema = components["schemas"];
  const capture = async (screen: string) => {
    const directory = process.env.SOURCING_SCREENSHOTS;
    const widths = directory ? [1440, 1280, 1024, 768, 390] : [1280];
    for (const width of widths) {
      await page.setViewportSize({ width, height: 720 });
      if (screen === "list") {
        const button = byId(`why-${alex.id}`);
        const right = await button.evaluate((element) => element.getBoundingClientRect().right);
        const edge = await byId("list").evaluate((element) => element.getBoundingClientRect().right);
        expect(right).toBeLessThanOrEqual(edge);
      }
      const filename = `${screen}-${appLocale}-${appTheme}-${width}.png`;
      await page.screenshot({
        path: directory ? `${directory}/${filename}` : test.info().outputPath(filename),
        animations: "disabled",
      });
    }
    await page.setViewportSize({ width: 1280, height: 720 });
  };
  let alex: Schema["JobProspect"];
  try {
    const unit = await owner.createUnit(`Sourcing ${randomUUID().slice(0, 8)}`);
    const member = (role: "recruiter" | "hiring_manager" | "interviewer") =>
      owner.createUser(`sourcing-${role}`, "member", [{ business_unit_id: unit, role }]);
    const recruiter = await member("recruiter");
    const manager = await member("hiring_manager");
    const interviewer = await member("interviewer");
    const job = await openJob(app, unit, recruiter, manager);
    await app.open(`/jobs/${job.id}`);
    await chooseLocale(page, appLocale);
    await page.getByTestId("job-sourcing-link").press("Enter");
    await expect(byId("page")).toBeVisible();
    const email = `${randomUUID()}@example.test`;
    const linked = `https://www.linkedin.com/in/${randomUUID()}`;
    const start = async (name: string) => {
      await click("import");
      await fill("full_name", name);
    };
    await start("Alex Example");
    await capture("import");
    await fill("email", "invalid");
    const url = job.url.replace(/\/jobs\/.+$/, "/crm/import-profile");
    app.monitor.expectErrorResponse({ url, status: 422 });
    await click("submit");
    await expect(page.getByTestId("field-sourcing-email-error")).toBeVisible();
    await fill("email", email);
    await fill("current_title", "Engineer");
    await fill("source_label", "conference");
    await click("timezone");
    await fill("zone-search", "Sao_Paulo");
    await click("zone-America/Sao_Paulo");
    await fill("skills", "Rust");
    await byId("skills").press("Enter");
    const imported = async () => {
      const pending = page.waitForResponse((response) => response.url() === url && response.ok());
      await click("submit");
      const result: Schema["ImportedProfile"] = await (await pending).json();
      await expect(byId(`row-${result.prospect.id}`)).toBeVisible();
      return result.prospect;
    };
    alex = await imported();
    await expect(byId(`candidate-${alex.id}`)).toHaveAttribute("href", `/candidates/${alex.candidate.id}`);
    await expect(byId(`job-${job.id}`)).toHaveAttribute("href", `/jobs/${job.id}`);
    await expect(byId(`row-${alex.id}`).getByTestId("candidate-notice-due")).toBeVisible();
    await start("Sam Example");
    await fill("phone", `+55119${randomInt(10000000, 99999999)}`);
    await fill("linkedin_url", linked);
    await click("submit");
    await expect(byId("list")).toContainText("Sam Example");
    await capture("list");
    await click(`why-${alex.id}`);
    await expect(page.getByRole("dialog")).toContainText("Rust");
    await page.keyboard.press("Escape");
    await choose("filter", "dismissed");
    await expect(byId("clear")).toBeVisible();
    await click("clear");
    await expect(byId("list")).toContainText("Alex Example");
    await start("Taylor Example");
    await fill("email", email);
    await fill("linkedin_url", linked);
    app.monitor.expectErrorResponse({ url, status: 409 });
    await click("submit");
    await expect(byId("conflict")).toBeVisible();
    for (const key of ["email", "linkedin_url"])
      await expect(byId(`holder-${key}`)).toHaveAttribute("href", /\/candidates\//);
    await click("cancel");
    await expect(byId("list")).not.toContainText("Taylor Example");
    const candidates = url.replace(/crm\/import-profile$/, "candidates");
    const attach = async (name: string, key: "phone" | "linkedin_url", value: string) => {
      const created = await page.request.post(candidates, {
        headers: { Origin: origin },
        data: { full_name: name, locale: appLocale, [key]: value },
      });
      expect(created.status()).toBe(201);
      await start(name);
      await fill(key, value);
      return imported();
    };
    const another = await attach("Alex Example", "linkedin_url", `https://www.linkedin.com/in/${randomUUID()}`);
    const phoneOnly = await attach("Lee Example", "phone", `+55119${randomInt(10000000, 99999999)}`);
    const phoneRow = byId(`row-${phoneOnly.id}`);
    await expect(phoneRow.getByTestId("candidate-notice-reason")).toHaveText(
      app.t("candidates.notice.reasons.channel_unavailable"),
    );
    const prospects = `${job.url}/prospects`;
    const isProspectList = (url: URL) => url.href.startsWith(prospects);
    await page.route(isProspectList, async (route) => {
      const response = await route.fetch();
      const data: Schema["ProspectList"] = await response.json();
      for (const item of data.items) {
        if (item.id === phoneOnly.id && item.candidate.privacy_notice) item.candidate.privacy_notice.overdue = true;
        if (item.id === alex.id) item.candidate.privacy_notice = null;
      }
      await route.fulfill({ response, json: data });
    });
    await page.reload();
    await expect(phoneRow.getByTestId("candidate-notice-due")).toContainText(app.t("candidates.notice.overdue"));
    await expect(byId(`row-${alex.id}`).getByTestId("candidate-notice")).toHaveCount(0);
    await page.unroute(isProspectList);
    const library = `${job.url}/outreach-sequences`;
    const dropAfterCommit = async (endpoint: string, status: number) => {
      app.monitor.expectFailedRequest(endpoint);
      await page.route(
        endpoint,
        async (route) => {
          if (route.request().method() !== "POST") return route.continue();
          const response = await route.fetch();
          expect(response.status()).toBe(status);
          await route.abort("connectionclosed");
        },
        { times: 1 },
      );
    };
    const row = byId(`row-${another.id}`);
    await expect(row.getByTestId("candidate-notice-reason")).toHaveText(app.t("candidates.notice.reasons.no_address"));
    await expect(row.getByTestId("candidate-notice-record")).toBeVisible();
    await row.getByTestId("candidate-notice-record").click();
    await page.getByTestId("field-candidate-notice-method").click();
    await page.getByTestId("candidate-notice-method-in_person").click();
    const detail = `${candidates}/${another.candidate.id}`;
    const date = page.getByTestId("field-candidate-notice-date");
    const givenOn = await date.inputValue();
    const submitNotice = page.getByTestId("candidate-notice-submit");
    const reread = await holdRequest(page, detail, (_, method) => method === "GET");
    const noticeUrl = `${detail}/privacy-notice`;
    let noticePosts = 0;
    page.on("request", (request) => {
      if (request.url() === noticeUrl && request.method() === "POST") noticePosts++;
    });
    await dropAfterCommit(noticeUrl, 200);
    await submitNotice.click();
    await reread.answered;
    let failedReads = 0;
    try {
      await expect(submitNotice).toBeDisabled();
      await expect(date).toHaveValue(givenOn);
      await expect(page.getByTestId("field-candidate-notice-method")).toHaveText(
        app.t("candidates.notice.methods.in_person"),
      );
      app.monitor.expectErrorResponse({ url: prospects, status: 503 });
      await page.route(
        isProspectList,
        async (route) => {
          failedReads++;
          await route.fulfill({
            status: 503,
            contentType: "application/problem+json",
            json: { type: "about:blank", title: "Service Unavailable", status: 503 },
          });
        },
        { times: 3 },
      );
    } finally {
      await reread.release();
    }
    const dialog = page.getByTestId("candidate-notice-dialog");
    await expect(dialog.getByTestId("sourcing-refresh-error")).toBeVisible();
    expect(failedReads).toBe(3);
    await expect(byId("error")).toBeVisible();
    await expect(byId("list")).toHaveCount(0);
    await expect(page.getByTestId("candidate-notice-error")).toHaveText(app.t("candidates.writeOutcomeUnknown"));
    await expect(page.getByTestId("candidate-notice-recovery-status")).toHaveText(
      app.t("candidates.notice.statuses.recorded"),
    );
    await expect(submitNotice).toBeDisabled();
    await dialog.getByTestId("sourcing-refresh-error-retry").click();
    await expect(row.getByTestId("candidate-notice-status")).toHaveText(app.t("candidates.notice.statuses.recorded"));
    await expect(dialog).toBeVisible();
    await expect(dialog.getByTestId("sourcing-refresh-error")).toHaveCount(0);
    await expect(byId("error")).toHaveCount(0);
    await expect(dialog.getByTestId("candidate-notice-recovery-status")).toHaveText(
      app.t("candidates.notice.statuses.recorded"),
    );
    await expect(dialog.getByTestId("candidate-notice-error")).toHaveText(app.t("candidates.writeOutcomeUnknown"));
    await expect(submitNotice).toBeDisabled();
    await page.getByTestId("candidate-notice-cancel").click();
    await expect(row.getByTestId("candidate-notice-record")).toHaveCount(0);
    expect(noticePosts).toBe(1);
    await click("new");
    await fill("name", "Unconfirmed");
    await fill("subject-0", "Hello");
    await fill("body-0", "Welcome");
    app.monitor.expectFailedRequest(library);
    await page.route(library, (route) => route.abort("connectionclosed"), { times: 1 });
    await click("save");
    await expect(byId("write-error")).toHaveText(app.t("sourcing.checkLibrary"));
    await expect(byId("save")).toBeDisabled();
    await click("check-library");
    await expect(byId("editor")).toHaveCount(0);
    await expect(byId("edit")).toHaveCount(0);

    await click("new");
    await fill("name", "Engineering");
    await fill("subject-0", "Hello {first_name}");
    await fill("body-0", "I saw your work at ");
    await choose("fact-0", "current_company");
    await fill("fallback-0", "your team");
    await click("insert-0");
    await expect(byId("warning-0")).toContainText(
      appLocale === "en-US" ? "shared templates" : "modelos compartilhados",
    );
    await click("add");
    await fill("subject-1", "Follow up");
    await fill("body-1", "About {job_title}");
    await capture("editor");
    const failLibraryRead = async () => {
      app.monitor.expectFailedRequest(library);
      await page.route(library, (route) => route.abort("connectionclosed"), { times: 1 });
    };
    await failLibraryRead();
    await dropAfterCommit(library, 201);
    await click("save");
    await expect(byId("write-error")).toHaveText(app.t("sourcing.checkLibrary"));
    await expect(byId("save")).toBeDisabled();
    await failLibraryRead();
    await click("check-library");
    await expect(byId("check-failed")).toBeVisible();
    await expect(byId("write-error")).toHaveText(app.t("sourcing.checkLibrary"));
    await expect(byId("save")).toBeDisabled();
    await click("check-library");
    await expect(byId("editor")).toHaveCount(0);
    await expect(byId("edit")).toHaveCount(1);
    await click("edit");
    await expect(byId("name")).toHaveValue("Engineering");
    await expect(byId("save")).toBeDisabled();
    await expect(byId("activate")).toBeVisible();
    await click("prospect");
    await expect(byId(`option-${another.id}`)).toBeVisible();
    await click(`option-${alex.id}`);
    await click("preview");
    await expect(byId("preview-0")).toContainText("Hello Alex");
    await expect(byId("preview-0")).toContainText("your team");
    await expect(byId("preview-1")).toContainText("Pipeline test role");
    await expect(byId("preview-0").locator("mark")).toHaveCount(2);
    await expect(byId("source-0")).toHaveText([
      `${app.t("sourcing.first_name")} → ${app.t("sourcing.full_name")}`,
      `${app.t("sourcing.current_company")} → ${app.t("sourcing.fallback")}`,
    ]);
    await byId("preview-0").scrollIntoViewIfNeeded();
    await capture("preview");
    const readLibrary = async () => {
      const response = await page.request.get(library);
      expect(response.ok()).toBeTruthy();
      const data: Schema["SequenceList"] = await response.json();
      expect(data.items).toHaveLength(1);
      const [sequence] = data.items;
      if (!sequence) throw new Error("Missing saved sequence");
      return sequence;
    };
    const sequence = await readLibrary();
    const endpoint = job.url.replace(/\/jobs\/.*$/, `/outreach-sequences/${sequence.id}`);
    const second = await page.context().newPage();
    try {
      await second.goto(`${origin}/jobs/${job.id}/sourcing`);
      const other = (id: string) => second.getByTestId(`sourcing-${id}`);
      await other("edit").click();
      await other("name").fill("Engineering team");
      await fill("body-1", "New text for {job_title}");
      await click("save");
      await expect(byId("save")).toBeDisabled();
      const patch = second.waitForRequest((request) => request.url() === endpoint && request.method() === "PATCH");
      await other("save").click();
      expect((await patch).postDataJSON()).toEqual({ name: "Engineering team" });
      await expect(other("body-1")).toHaveValue("New text for {job_title}");
      await expect(other("save")).toBeDisabled();

      // The first tab still has the old revision. A reused ID must never pair new text with it.
      await click("preview");
      await expect(byId("preview-changed")).toBeVisible();
      await expect(byId("preview-1")).toHaveCount(0);
      await expect(byId("body-1")).toHaveValue("New text for {job_title}");
      await click("preview");
      await expect(byId("preview-1")).toContainText("New text for Pipeline test role");

      await other("add").click();
      await other("subject-2").fill("\u{1D400} {first_name}{current_title} / {first_name} / {first_name}");
      await other("body-2").fill("{first_name} / {current_title} / {first_name}");
      await other("save").click();
      await expect(other("save")).toBeDisabled();
      await click("preview");
      await expect(byId("subject-2")).toHaveValue(
        "\u{1D400} {first_name}{current_title} / {first_name} / {first_name}",
      );
      await expect(byId("preview-2")).toHaveCount(0);
      await click("preview");
      await expect(byId("preview-2").locator("mark")).toHaveText([
        "Alex",
        "Engineer",
        "Alex",
        "Alex",
        "Alex",
        "Engineer",
        "Alex",
      ]);
      await expect(byId("preview-2").locator("mark").first()).toHaveAttribute("title", app.t("sourcing.full_name"));
      await expect(byId("preview-2").locator("mark").nth(1)).toHaveAttribute("title", app.t("sourcing.current_title"));
      await click("prospect");
      await click(`option-${another.id}`);
      await click("preview");
      await expect(byId("missing-2")).toContainText(app.t("sourcing.current_title"));
      await expect(byId("preview-2").locator("mark")).toHaveCount(0);
      await click("prospect");
      await click(`option-${alex.id}`);
      await fill("subject-2", "{current_company}");
      await fill("body-2", "{first_name} {headline}");
      await click("save");
      await click("preview");
      await expect(byId("preview-2").locator("mark")).toHaveCount(0);
      await expect(byId("source-2")).toHaveText(`${app.t("sourcing.first_name")} → ${app.t("sourcing.full_name")}`);
      await expect(byId("missing-2")).toHaveText(
        `${app.t("sourcing.missing")} ${app.t("sourcing.current_company")}, ${app.t("sourcing.headline")}`,
      );
      await click("remove-2");
      await click("save");
      await expect(byId("save")).toBeDisabled();
    } finally {
      await second.close();
    }
    await dropAfterCommit(`${endpoint}/activate`, 200);
    await click("activate");
    await click("confirm");
    await expect(byId("active")).toBeVisible();
    await expect(byId("write-error")).toHaveText(app.t("sourcing.reconciled"));
    await expect(byId("name")).toHaveValue("Engineering team");
    await expect(byId("activate")).toHaveCount(0);
    await click("add");
    await choose("channel-2", "sms");
    await fill("body-2", "Hi {first_name}");
    await expect(byId("count-2")).toContainText(String(986 + origin.length));
    await click("up-2");
    await expect(byId("body-1")).toHaveValue("Hi {first_name}");
    await click("down-1");
    await click("remove-2");
    await click("add");
    await choose("channel-2", "whatsapp");
    await fill("template-2", "intro");
    await fill("language-2", "en_US");
    for (const [index, fact] of ["first_name", "current_company", "current_title"].entries()) {
      await click("parameter-2");
      await choose(`mapping-2-${index}`, fact);
    }
    await click("save");
    await click("preview");
    await expect(byId("preview-2")).toBeVisible();
    await expect(byId("value-2-0")).toContainText("Alex");
    await expect(byId("value-2-1")).toContainText(appLocale === "en-US" ? "Company" : "Empresa");
    await expect(byId("value-2-2")).toContainText("Engineer");
    await expect(byId("source-2")).toHaveText([
      `${app.t("sourcing.first_name")} → ${app.t("sourcing.full_name")}`,
      `${app.t("sourcing.current_title")} → ${app.t("sourcing.current_title")}`,
    ]);
    await expect(byId("missing-2")).toHaveText(`${app.t("sourcing.missing")} ${app.t("sourcing.current_company")}`);
    await click("archive");
    await click("confirm");
    await expect(byId("archived")).toBeVisible();
    await signInAs(page, origin, manager);
    await page.goto(`/jobs/${job.id}/sourcing`);
    await expect(byId("list")).toContainText("Alex Example");
    await expect(page.getByTestId("candidate-notice-record")).toHaveCount(0);
    await expect(byId("import")).toHaveCount(0);
    await expect(byId("new")).toHaveCount(0);
    await expect(byId("edit")).toHaveCount(0);
    await signInAs(page, origin, interviewer);
    await app.open(`/jobs/${job.id}`);
    await expect(page.getByTestId("job-heading")).toBeVisible();
    await expect(page.getByTestId("job-sourcing-link")).toHaveCount(0);
    await page.goto(`/jobs/${job.id}/sourcing`);
    await expect(page.getByTestId("forbidden-page")).toBeVisible();
  } finally {
    await owner.dispose();
  }
});
