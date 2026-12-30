import { describe, expect, it } from "vitest";

import { contactText, enrollmentRequest, messageText } from "./enrollment";

const available = { available: true, reason: null };
const check = {
  recipient: available,
  email: available,
  phone: null,
  recipient_country: "BR",
  recipient_timezone: "America/Sao_Paulo",
  first_send_at: "2027-01-04T12:00:00Z",
  missing_facts: [],
};

describe("Enrollment", () => {
  it("sends only an explicit override and requires a fresh phone attestation", () => {
    expect(enrollmentRequest(check, "one", check.recipient_timezone, false)).toEqual({ sequence_id: "one" });
    const phone = { ...check, phone: available };
    expect(enrollmentRequest(phone, "one", "UTC", false)).toBeNull();
    expect(enrollmentRequest(phone, "one", "UTC", true)).toEqual({
      sequence_id: "one",
      timezone: "UTC",
      contact_attestation: true,
    });
  });
  it("blocks each independent restriction, even with permission to contact", () => {
    for (const blocked of [
      { ...check, recipient: { available: false, reason: "unavailable" as const } },
      { ...check, email: { available: false, reason: "no_address" as const } },
      { ...check, phone: { available: false, reason: "enrolled_elsewhere" as const } },
      { ...check, missing_facts: [{ placeholder: "skill", step_id: "first" }] },
      { ...check, first_send_at: null },
    ])
      expect(enrollmentRequest(blocked, "one", "UTC", true)).toBeNull();
  });
  it("uses the exact recipient pack for each locale", async () => {
    for (const [country, pack] of [
      ["BR", "br"],
      ["US", "us"],
      ["FR", "eu"],
      ["GB", "generic"],
    ] as const) {
      for (const locale of ["en-US", "pt-BR"] as const) {
        const { readFile } = await import("node:fs/promises");
        const text = await readFile(
          new URL(
            `../../../../crates/ats-core/src/country_packs/${pack}/outreach/contact_attestation.${locale}.txt`,
            import.meta.url,
          ),
          "utf8",
        );
        expect(contactText(country, locale)).toBe(text.trimEnd());
      }
    }
  });
  it("keeps plain text and labels links without showing their tokens", () => {
    expect(
      messageText(
        "<b>Hi</b> https://example.org/outreach/opt-out#token=secret.\n{notice_link} https://site.test/path",
        { optOut: "[Stop]", notice: "[Notice]", link: "[Link]" },
      ),
    ).toBe("<b>Hi</b> [Stop].\n[Notice] [Link]");
  });
});
