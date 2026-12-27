import { type KeyboardEvent, useRef, useState } from "react";

import { useTranslation } from "react-i18next";

import { OverlapGlyph } from "@/components/brand/overlap-glyph";
import { Badge } from "@/components/ui/badge";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import type { FitSummary } from "@/lib/matching-fit";
import { cn } from "@/lib/utils";

/** Signal Jade marks a high match only (`BRAND_GUIDELINES.md` §3); the rest stays neutral. */
const TIER_CLASSES = {
  high: "bg-signal-subtle text-signal-foreground border-transparent",
  medium: "border-border bg-card text-foreground",
  low: "border-border bg-card text-muted-foreground",
} as const;

export function useScoreText() {
  const { i18n } = useTranslation();
  const format = new Intl.NumberFormat(i18n.language, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  return (score: string | number) => format.format(Number(score));
}

/**
 * A score, "Pending", or "Not scored" with its reason. A score is shown only for a current
 * evaluation: the API never sends one otherwise (spec §7.6).
 */
export function FitBadge({
  fit,
  testId,
  className,
  onReasonKeyDown,
}: {
  fit: FitSummary;
  testId: string;
  className?: string;
  /** For a list that moves the focus with keys, such as a board column. */
  onReasonKeyDown?: ((event: KeyboardEvent) => void) | undefined;
}) {
  const { t } = useTranslation();
  const scoreText = useScoreText();
  const [reasonOpen, setReasonOpen] = useState(false);
  const reasonButton = useRef<HTMLButtonElement>(null);
  const reason = fit.reason ? t(`jobs.matching.reasons.${fit.reason}`) : null;
  if (fit.status === "scored" && fit.score !== null && fit.tier) {
    return (
      <Badge
        variant="outline"
        className={cn("ps-1.5 font-semibold tabular-nums", TIER_CLASSES[fit.tier], className)}
        data-testid={testId}
        data-status={fit.status}
        data-tier={fit.tier}
      >
        <OverlapGlyph score={fit.score_100 ?? Number(fit.score) * 20} />
        <span className="sr-only">{t(`jobs.matching.tiers.${fit.tier}`)}: </span>
        {scoreText(fit.score)}
      </Badge>
    );
  }
  const label = t(fit.status === "pending" ? "jobs.matching.pending" : "jobs.matching.notScored");
  return (
    <span className={cn("inline-flex flex-wrap items-center gap-2", className)}>
      <Badge
        variant="outline"
        className="text-muted-foreground font-normal"
        data-testid={testId}
        data-status={fit.status}
      >
        {label}
      </Badge>
      {reason ? (
        // A card row cuts a long reason: focus, hover or a tap shows all of it.
        <TooltipProvider>
          <Tooltip
            open={reasonOpen}
            // Focus can scroll the card into view, and a scroll closes a tooltip. The reason stays
            // open while its button has the focus; blur and Escape close it.
            onOpenChange={(open) => setReasonOpen(open || document.activeElement === reasonButton.current)}
          >
            <TooltipTrigger asChild>
              <button
                ref={reasonButton}
                type="button"
                className="text-muted-foreground focus-visible:outline-ring min-w-0 truncate rounded-md text-start text-xs focus-visible:outline-2 focus-visible:-outline-offset-2"
                data-testid={`${testId}-reason`}
                data-reason={fit.reason}
                // The tooltip closes on a press by default, so a tap would never show it.
                onPointerDown={(event) => event.preventDefault()}
                onKeyDown={onReasonKeyDown}
                onClick={(event) => {
                  event.preventDefault();
                  setReasonOpen(true);
                }}
              >
                {reason}
              </button>
            </TooltipTrigger>
            <TooltipContent
              data-testid={`${testId}-reason-full`}
              hideWhenDetached
              onEscapeKeyDown={(event) => {
                event.preventDefault();
                setReasonOpen(false);
              }}
            >
              {reason}
            </TooltipContent>
          </Tooltip>
        </TooltipProvider>
      ) : null}
    </span>
  );
}

/** The horizontal micro-bar of a value from 0 to 1000 (`FRONTEND_GUIDELINES.md` §B). */
export function MicroBar({ perMille }: { perMille: number }) {
  return (
    <span aria-hidden="true" className="bg-muted block h-1.5 w-full overflow-hidden rounded-full">
      <span className="bg-signal grow-x block h-full rounded-full" style={{ width: `${perMille / 10}%` }} />
    </span>
  );
}
