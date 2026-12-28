import { CircleCheck } from "lucide-react";
import { useTranslation } from "react-i18next";

import { isApiError } from "@/lib/api-client";
import type { ApplicationConfirmation } from "@/lib/fast-apply";

/** The page's words for each `consent` value of a confirmation (spec §7.6). */
export function ConfirmationOutcome({
  confirmation,
  organizationName,
  talentPool = false,
}: {
  confirmation: ApplicationConfirmation;
  organizationName: string;
  /** A request to join the talent pool, which is no application. */
  talentPool?: boolean;
}) {
  const { t } = useTranslation();
  const purposes = confirmation.granted.map((purpose) => t(`jobs.fastApply.purposes.${purpose}`)).join("; ");
  return (
    <div role="status" className="grid gap-2" data-testid="confirmation-outcome">
      <h2 className="font-display flex items-center gap-2 text-2xl font-semibold tracking-tight">
        <CircleCheck aria-hidden="true" size={18} strokeWidth={1.75} className="shrink-0" />
        {t(talentPool ? "jobs.fastApply.outcome.talentPoolTitle" : "jobs.fastApply.outcome.title")}
      </h2>
      <p data-testid={`confirmation-consent-${confirmation.consent}`}>
        {t(`jobs.fastApply.outcome.${confirmation.consent}`, { organization: organizationName, purposes })}
      </p>
    </div>
  );
}

/** A translation key under `jobs.fastApply.code.errors` for a confirmation that did not happen. */
export function confirmationFailure(error: unknown): "code" | "rateLimited" | "unavailable" | "jobClosed" | "cap" {
  if (!isApiError(error)) return "unavailable";
  if (error.type === "urn:talvoro:problem:job-state-conflict") return "jobClosed";
  if (error.type === "urn:talvoro:problem:submission-cap") return "cap";
  if (error.status === 429) return "rateLimited";
  if (error.status === 422) return "code";
  return "unavailable";
}
