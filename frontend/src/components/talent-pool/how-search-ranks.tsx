import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { BRANCH_DEPTH, MAX_RESULTS, RRF_K } from "@/lib/talent-pool";

/** Reciprocal Rank Fusion with its constants (spec §6.5). */
export function HowSearchRanks() {
  const { t } = useTranslation();
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button variant="ghost" size="sm" data-testid="talent-how-ranks">
          {t("talentPool.ranking.title")}
        </Button>
      </PopoverTrigger>
      <PopoverContent className="flex flex-col gap-2" data-testid="talent-how-ranks-content">
        <p>{t("talentPool.ranking.branches", { depth: BRANCH_DEPTH })}</p>
        <p className="bg-muted rounded-md px-2 py-1 font-mono text-xs">
          {t("talentPool.ranking.formula", { k: RRF_K })}
        </p>
        <p>{t("talentPool.ranking.order", { max: MAX_RESULTS })}</p>
      </PopoverContent>
    </Popover>
  );
}
