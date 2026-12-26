/**
 * The translated names of a job's values (job requisitions spec §9 S5): statuses, workplace types,
 * salary periods, languages, contract types, and a job's pay. The API sends IDs and
 * codes; the names come from the locale bundles, and money from `Intl`.
 */
import { useTranslation } from "react-i18next";

import { isTranslationKey } from "@/lib/i18n";
import type { Job, JobLanguage, JobStatus, SalaryPeriod, WorkplaceType } from "@/lib/jobs/api";
import { formatSalaryRange } from "@/lib/jobs/money";
import { currencyExponent } from "@/lib/jobs/reference-data";

export type JobLabels = {
  status: (status: JobStatus) => string;
  workplaceType: (type: WorkplaceType) => string;
  period: (period: SalaryPeriod) => string;
  language: (language: JobLanguage) => string;
  /**
   * A contract type's name in the UI locale, by pack and ID (spec §6.1); the API's `en-US` label
   * for a type the bundles do not name yet.
   */
  contractType: (pack: string, id: string, apiLabel?: string, locale?: string) => string;
  /**
   * The name of a contract type that the pack at hand does not have, from whichever pack names it,
   * or else its ID.
   */
  otherPackContractType: (id: string) => string;
  /** The job's pay with `Intl`, such as "R$ 8.000,00 – R$ 12.000,00 per month", or `null`. */
  salary: (
    salary: Pick<NonNullable<Job["salary"]>, "currency" | "period" | "min_cents" | "max_cents"> | null | undefined,
  ) => string | null;
};

const CONTRACT_TYPE_PACKS = ["us", "eu", "br", "generic"] as const;

export function useJobLabels(locale?: JobLanguage): JobLabels {
  const { t, i18n } = useTranslation(undefined, { lng: locale });

  return {
    status: (status) => t(`jobs.statuses.${status}`),
    workplaceType: (type) => t(`jobs.workplaceTypes.${type}`),
    period: (period) => t(`jobs.salaryPeriods.${period}`),
    language: (language) => t(`jobs.languages.${language}`),
    contractType: (pack, id, apiLabel, locale) => {
      const key = `jobs.contractTypes.${pack}.${id}`;
      return isTranslationKey(i18n, key) ? i18n.getFixedT(locale ?? i18n.language)(key) : (apiLabel ?? id);
    },
    otherPackContractType: (id) => {
      const key = CONTRACT_TYPE_PACKS.map((pack) => `jobs.contractTypes.${pack}.${id}`).find((candidate) =>
        isTranslationKey(i18n, candidate),
      );
      return key ? i18n.getFixedT(locale ?? i18n.language)(key) : id;
    },
    salary: (salary) => {
      if (!salary) {
        return null;
      }
      const exponent = currencyExponent(salary.currency);
      if (exponent === undefined) {
        return null;
      }
      const amount = formatSalaryRange(locale ?? i18n.language, salary, exponent);
      return t(`jobs.salaryPerPeriod.${salary.period}`, { amount });
    },
  };
}
