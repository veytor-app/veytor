import { useTranslation } from "react-i18next";

import { Contact } from "./contact";
import { useProblemText } from "./problem-text";
import type { Lookup } from "./talent-pool-page";

/** The holders of a looked-up key (spec §7.2a), each with the kind of key that matched. */
export function LookupResult({ id, lookup }: { id: string; lookup: Lookup }) {
  const { t } = useTranslation();
  const problemText = useProblemText();
  return (
    <div
      className="bg-card shadow-card rounded-xl border p-3 text-sm"
      aria-live="polite"
      data-testid={`talent-lookup-${id}`}
    >
      {lookup.status === "pending" ? (
        <p className="text-muted-foreground">{t("talentPool.lookup.pending")}</p>
      ) : lookup.status === "failed" ? (
        <p role="alert" className="text-destructive">
          {problemText(lookup.error)}
        </p>
      ) : lookup.result.items.length === 0 ? (
        <p data-testid="talent-lookup-empty">{t("talentPool.lookup.empty")}</p>
      ) : (
        <ul className="flex flex-col divide-y">
          {lookup.result.items.map((match) => (
            <li key={match.key} className="flex flex-wrap items-center justify-between gap-2 py-2 first:pt-0 last:pb-0">
              <Contact candidate={match.candidate} testId="talent-match" />
              <span className="text-muted-foreground text-xs" data-testid="talent-match-key">
                {t(`talentPool.lookup.foundBy.${match.key}`)}
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
