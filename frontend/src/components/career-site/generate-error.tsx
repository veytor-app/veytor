import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { formatBudgetRenewal } from "@/components/jobs/job-architect";
import { hasOrgPermission, useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import { isCareerWriteOutcomeUnknown } from "@/lib/career-site";
import { AI_NOT_CONFIGURED_TYPE, BUDGET_EXHAUSTED_TYPE, RATE_LIMITED_TYPE } from "@/lib/jobs/api";
import { isNotSent } from "@/lib/not-sent";

/** Why the site could not be generated. The AI causes share their wording with "Draft with AI". */
export function GenerateError({ error }: { error: Error }) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const type = isApiError(error) ? error.type : "";
  const wait = isApiError(error) ? error.retryAfterSeconds : undefined;
  let message = t("jobs.careerSite.writeFailed");
  if (isNotSent(error)) message = t("errors.notSent");
  else if (isCareerWriteOutcomeUnknown(error)) message = t("jobs.careerSite.unconfirmed");
  else if (type === AI_NOT_CONFIGURED_TYPE) message = t("jobs.architect.errors.notConfigured");
  else if (type === RATE_LIMITED_TYPE)
    message =
      wait === undefined
        ? t("jobs.architect.errors.rateLimited")
        : t("jobs.architect.errors.rateLimitedAfter", { count: wait });
  else if (type === BUDGET_EXHAUSTED_TYPE)
    message =
      wait === undefined
        ? t("jobs.architect.errors.budgetExhausted")
        : t("jobs.architect.errors.budgetExhaustedUntil", {
            moment: formatBudgetRenewal(wait, new Date(), i18n.language),
          });
  else if (isApiError(error) && error.status === 502) message = t("jobs.architect.errors.upstream");
  return (
    <div role="alert" className="text-destructive grid gap-1 rounded-md border p-3 text-sm" data-testid="career-error">
      <p>{message}</p>
      {type === AI_NOT_CONFIGURED_TYPE &&
        (hasOrgPermission(me, "llm_credentials.manage") ? (
          <Link to="/settings/ai" className="text-foreground w-fit underline underline-offset-4">
            {t("jobs.architect.errors.notConfiguredLink")}
          </Link>
        ) : (
          <p className="text-muted-foreground">{t("jobs.architect.errors.notConfiguredAsk")}</p>
        ))}
    </div>
  );
}
