import { useTranslation } from "react-i18next";

import { isApiError } from "@/lib/api-client";

/** The message of a failed talent pool request. */
export function useProblemText(): (error: unknown) => string {
  const { t } = useTranslation();
  return (error) => {
    if (isApiError(error)) {
      const code = error.errors?.find((item) => item.code)?.code;
      if (code === "talent_search.postal_code_unknown") {
        return t("talentPool.problems.postalCodeUnknown");
      }
      if (code === "talent_search.translation_invalid") {
        return t("talentPool.problems.translationInvalid");
      }
      if (code === "talent_search.empty_query") {
        return t("talentPool.problems.emptyQuery");
      }
      if (error.status === 429) {
        return error.retryAfterSeconds
          ? t("talentPool.problems.rateLimitedAfter", { seconds: error.retryAfterSeconds })
          : t("talentPool.problems.rateLimited");
      }
      if (error.status === 403) {
        return t("talentPool.problems.forbidden");
      }
    }
    return t("talentPool.problems.failed");
  };
}
