import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
import type { Candidate, CandidateKey } from "@/lib/candidates";

/**
 * The candidate's name as the API sends it: shortened for a masked viewer (EE `client_reviewer`),
 * and "Erased" once the candidate was anonymized. The API lists the hidden fields in
 * `masked_fields` but not the shortened name, so any masked field marks the name as masked too.
 */
export function CandidateName({ candidate, testId }: { candidate: Candidate; testId: string }) {
  const { t } = useTranslation();
  if (candidate.full_name == null) {
    return (
      <span className="text-muted-foreground italic" data-testid={testId} data-anonymized="true">
        {t("candidates.anonymized")}
      </span>
    );
  }
  return (
    <span data-testid={testId} data-masked={candidate.masked_fields.length > 0} {...USER_CONTENT}>
      {candidate.full_name}
    </span>
  );
}

/**
 * An identity key: "Hidden" when masked for the viewer, "Not given" when empty,
 * else the value.
 */
export function CandidateContact({
  candidate,
  field,
  testId,
}: {
  candidate: Candidate;
  field: CandidateKey;
  testId: string;
}) {
  const { t } = useTranslation();
  if (candidate.masked_fields.includes(field)) {
    return (
      <span className="text-muted-foreground italic" data-testid={testId} data-masked="true">
        {t("candidates.masked")}
      </span>
    );
  }
  const value = field === "tax_id" ? (candidate.tax_id?.on_file ? t("candidates.onFile") : null) : candidate[field];
  if (value == null) {
    return (
      <span className="text-muted-foreground" data-testid={testId}>
        {candidate.anonymized_at ? t("candidates.anonymized") : t("candidates.notGiven")}
      </span>
    );
  }
  return (
    <span className="break-all" data-testid={testId} data-masked="false" {...(field === "tax_id" ? {} : USER_CONTENT)}>
      {value}
    </span>
  );
}

export function visibleCandidateKey(candidate: Candidate, field: CandidateKey): boolean {
  return (
    candidate.masked_fields.includes(field) ||
    (field === "tax_id" ? candidate.tax_id?.on_file === true : Boolean(candidate[field]))
  );
}
