import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
import { contactLine, type TalentContact } from "@/lib/talent-pool";

/** A candidate's name, linked to their page, with one contact line under it (spec §9 S4 item 5). */
export function Contact({ candidate, testId }: { candidate: TalentContact; testId: string }) {
  const { t } = useTranslation();
  const line = contactLine(candidate);
  return (
    <span className="flex min-w-0 flex-col">
      <Link
        to="/candidates/$candidateId"
        params={{ candidateId: candidate.id }}
        className="text-foreground truncate font-medium underline-offset-4 hover:underline"
        data-testid={`${testId}-link`}
        {...(candidate.anonymized ? {} : { title: candidate.full_name, ...USER_CONTENT })}
      >
        {candidate.anonymized ? t("candidates.anonymized") : candidate.full_name}
      </Link>
      {line.kind === "value" ? (
        <span className="text-muted-foreground text-xs break-all" data-testid={`${testId}-contact`} {...USER_CONTENT}>
          {line.value}
        </span>
      ) : line.kind === "none" && !candidate.anonymized ? (
        <span className="text-muted-foreground text-xs italic" data-testid={`${testId}-contact`}>
          {t("talentPool.noEmail")}
        </span>
      ) : null}
    </span>
  );
}
