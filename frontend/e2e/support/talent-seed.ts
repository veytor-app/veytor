/**
 * Seeds a talent pool through the API, as the product would fill it: candidates a recruiter adds,
 * consents each one decides in the portal, and resumes the fake provider reads (its plain-text
 * fixture format, one fact per line).
 */
import type { Browser } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";
import { CandidatePortalApi } from "./candidates";
import { emailedPortalLink } from "./mailpit";
import type { OwnerApi } from "./team-api";
import { uniqueEmail } from "./team-api";

export type PoolCandidate = {
  name: string;
  city: { postalCode: string; name: string };
  positions: { title: string; start: string; end?: string }[];
  skills: string[];
  preferences?: components["schemas"]["JobPreferences"];
  consents: "both" | "ai_only" | "talent_pool_withdrawn";
  /** What the record keeps besides the name once the consents are decided. */
  contact?: { phone: string } | { taxId: string };
};

/** A PDF resume in the fake provider's fixture format. */
export async function resumePdf(
  browser: Browser,
  candidate: Pick<PoolCandidate, "city" | "positions" | "skills">,
): Promise<Buffer> {
  const window = (start: string, end?: string) => `${start}..${end ?? ""}`;
  const first = candidate.positions.at(-1)?.start ?? "2020-01";
  const lines = [
    "VEYTOR-RESUME-FIXTURE 1",
    `Location: BR | ${candidate.city.postalCode} | ${candidate.city.name}`,
    ...candidate.positions.map(({ title, start, end }) => `Position: ${title} | Example Co | ${start} | ${end ?? ""}`),
    ...candidate.skills.map((skill) => `Skill: ${skill} | ${window(first)}`),
  ];
  const sheet = await browser.newPage();
  await sheet.setContent(lines.map((line) => `<div style="font: 12px sans-serif">${line}</div>`).join(""));
  const pdf = await sheet.pdf();
  await sheet.close();
  return pdf;
}

/** Adds one candidate to `unit` and returns their ID. */
export async function seedPoolCandidate(
  {
    browser,
    owner,
    appOrigin,
    unit,
    locale,
  }: {
    browser: Browser;
    owner: OwnerApi;
    appOrigin: string;
    unit: string;
    locale: "en-US" | "pt-BR";
  },
  candidate: PoolCandidate,
): Promise<string> {
  const email = uniqueEmail(owner.account, "pool");
  const contact = candidate.contact;
  const id = await owner.createCandidate(unit, {
    fullName: candidate.name,
    email,
    locale,
    countryCode: "BR",
    ...(contact && "phone" in contact ? { phone: contact.phone } : {}),
    ...(contact && "taxId" in contact ? { taxId: { kind: "cpf", value: contact.taxId } } : {}),
  });

  const portal = await CandidatePortalApi.signIn(
    appOrigin,
    await emailedPortalLink(email, owner.account.organizationSlug, 1),
  );
  await portal.decideConsent("ai_scoring", "grant");
  if (candidate.consents !== "ai_only") {
    await portal.decideConsent("talent_pool", "grant");
  }
  await owner.uploadResume(unit, id, await resumePdf(browser, candidate));
  if (candidate.consents === "talent_pool_withdrawn") {
    await portal.decideConsent("talent_pool", "withdraw");
  }
  await portal.dispose();

  const changes: components["schemas"]["UpdateCandidate"] = {
    ...(candidate.preferences ? { job_preferences: candidate.preferences } : {}),
    ...(contact ? { email: null } : {}),
  };
  if (Object.keys(changes).length > 0) {
    await owner.updateCandidate(unit, id, changes);
  }
  return id;
}
