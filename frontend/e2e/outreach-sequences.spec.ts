import { expect, test } from "./support/app-test";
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
  const capture = async (screen: string) => {
    const directory = process.env.SOURCING_SCREENSHOTS;
    const widths = directory ? [1440, 1280, 1024, 768, 390] : [1280];
    for (const width of widths) {
      await page.setViewportSize({ width, height: 720 });
      if (screen === "list") {
        const button = page.getByRole("row").filter({ hasText: "Alex Example" }).getByRole("button");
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
    await click("submit");
    await expect(byId("list")).toContainText("Alex Example");
    await start("Sam Example");
    await fill("phone", `+55119${randomInt(10000000, 99999999)}`);
    await fill("linkedin_url", linked);
    await click("submit");
    await expect(byId("list")).toContainText("Sam Example");
    await capture("list");
    await page.getByRole("row").filter({ hasText: "Alex Example" }).getByRole("button").click();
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
    await click("save");
    await expect(byId("activate")).toBeVisible();
    await click("prospect");
    await page.getByRole("option", { name: "Alex Example" }).click();
    await click("preview");
    await expect(byId("preview-0")).toContainText("Hello Alex");
    await expect(byId("preview-0")).toContainText("your team");
    await expect(byId("preview-1")).toContainText("Pipeline test role");
    await expect(byId("preview-0").locator("mark")).toHaveCount(2);
    await byId("preview-0").scrollIntoViewIfNeeded();
    await capture("preview");
    await click("activate");
    await click("confirm");
    await expect(byId("active")).toBeVisible();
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
    await click("archive");
    await click("confirm");
    await expect(byId("archived")).toBeVisible();
    await signInAs(page, origin, manager);
    await page.goto(`/jobs/${job.id}/sourcing`);
    await expect(byId("list")).toContainText("Alex Example");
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
