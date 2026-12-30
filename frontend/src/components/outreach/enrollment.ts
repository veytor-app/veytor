import type { components } from "@/lib/api-types.gen";
import { tableRows } from "@/lib/jobs/reference-data";

import members from "../../../../crates/ats-core/src/country_packs/eu/member_states.tsv?raw";

export type Schema = components["schemas"];
export type Check = Schema["EnrollmentCheck"];
export type Enrollment = Schema["OutreachEnrollment"];

const texts = import.meta.glob<string>(
  "../../../../crates/ats-core/src/country_packs/*/outreach/contact_attestation.*.txt",
  { eager: true, query: "?raw", import: "default" },
);
const eu = new Set(tableRows(members).map((row) => row[0]));

export function contactText(country: string, locale: Schema["CandidateLocale"]) {
  const pack = country === "BR" || country === "US" ? country.toLowerCase() : eu.has(country) ? "eu" : "generic";
  const text =
    texts[`../../../../crates/ats-core/src/country_packs/${pack}/outreach/contact_attestation.${locale}.txt`];
  if (!text) throw new Error("Missing outreach contact text");
  return text.trimEnd();
}

export function enrollmentRequest(
  check: Check,
  sequenceId: string,
  zone: string,
  attested: boolean,
): Schema["EnrollRequest"] | null {
  if (
    !check.recipient.available ||
    check.email?.available === false ||
    check.phone?.available === false ||
    (!check.email && !check.phone) ||
    check.missing_facts.length ||
    !check.first_send_at ||
    (check.phone && !attested)
  )
    return null;
  return {
    sequence_id: sequenceId,
    ...(zone !== check.recipient_timezone && { timezone: zone }),
    ...(check.phone && { contact_attestation: true }),
  };
}

export function messageText(text: string, labels: { optOut: string; notice: string; link: string }) {
  return text.replace(/\{(?:opt_out_link|notice_link)\}|(?:https?:\/\/|www\.)[^\s<>"']+/gi, (value) => {
    const label = /opt_out_link|\/outreach\/opt-out/i.test(value)
      ? labels.optOut
      : /notice_link|\/outreach\/notice/i.test(value)
        ? labels.notice
        : labels.link;
    return label + (value.match(/[.,;!?]+$/)?.[0] ?? "");
  });
}
