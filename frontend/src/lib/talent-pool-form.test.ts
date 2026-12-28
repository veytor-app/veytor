import { describe, expect, it } from "vitest";

import { EMPTY_FIELDS } from "./fast-apply";
import { talentPoolMessageKey, validateTalentPool } from "./talent-pool-form";

const form = { files: { max_bytes: 1_048_576, accepted: ["pdf" as const] } };
const resume = new File(["resume"], "resume.pdf", { type: "application/pdf" });
const filled = { ...EMPTY_FIELDS, fullName: "Example Candidate", email: "candidate@example.test" };

describe("talent pool form", () => {
  it("requires the talent pool consent and leaves AI scoring optional", () => {
    expect(validateTalentPool(filled, resume, form)).toEqual({ "consent-talent_pool": "consentRequired" });
    expect(validateTalentPool({ ...filled, consents: ["ai_scoring"] }, resume, form)).toEqual({
      "consent-talent_pool": "consentRequired",
    });
    expect(validateTalentPool({ ...filled, consents: ["talent_pool"] }, resume, form)).toEqual({});
  });

  it("requires an email even when a phone number is given", () => {
    const fields = { ...filled, email: "", usePhone: true, phone: "+1 202 555 0100", consents: ["talent_pool"] };
    expect(validateTalentPool(fields, resume, form)).toEqual({ email: "emailRequired" });
  });

  it("refuses a national phone number that has no country", () => {
    const fields = { ...filled, consents: ["talent_pool"], phone: "(202) 555-0100" };
    expect(validateTalentPool(fields, resume, form)).toEqual({ phone: "phone" });
    expect(validateTalentPool({ ...fields, phoneCountry: "US" }, resume, form)).toEqual({});
    expect(validateTalentPool({ ...fields, phone: "+1 202 555 0100" }, resume, form)).toEqual({});
    expect(validateTalentPool({ ...fields, phone: "00 1 202 555 0100" }, resume, form)).toEqual({});
  });

  it("words a failure for the talent pool, not for a job", () => {
    expect(talentPoolMessageKey("closed")).toBe("jobs.poolForm.errors.closed");
    expect(talentPoolMessageKey("formChanged")).toBe("jobs.poolForm.errors.formChanged");
    expect(talentPoolMessageKey("noticeChanged")).toBe("jobs.fastApply.errors.noticeChanged");
  });
});
