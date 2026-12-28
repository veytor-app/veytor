import { useTranslation } from "react-i18next";

import type { ExportGap } from "@/lib/export-completeness";

/**
 * Says that an export is incomplete and who answers the rest, with the count when the downloaded
 * file gave one. The candidate's text names no other person and no earlier address.
 */
export function IncompleteExport({ audience, gap }: { audience: "staff" | "candidate"; gap?: ExportGap | undefined }) {
  const { t } = useTranslation();
  return (
    <span data-testid="export-incomplete">
      {gap?.records
        ? t(`privacy.incomplete.${audience}.counted`, { count: gap.records })
        : t(`privacy.incomplete.${audience}.uncounted`)}
      {gap?.records && gap.offers ? ` ${t(`privacy.incomplete.${audience}.offers`)}` : null}{" "}
      {t(`privacy.incomplete.${audience}.rest`)}
    </span>
  );
}
