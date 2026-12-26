import { useRef, useState } from "react";

import { CircleCheck, CircleMinus, CircleQuestionMark, CircleX, Quote } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { type CitationSpan, ResumeViewer } from "@/components/resumes/resume-viewer";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import type { FitEvaluation } from "@/lib/matching-fit";

type Explanation = NonNullable<FitEvaluation["explanation"]>;
type Item = Explanation["items"][number];

const DIMENSIONS = ["skill_relevance", "experience_relevance"] as const;

const POLARITY_ICONS = {
  supporting: CircleCheck,
  contradicting: CircleX,
  missing: CircleMinus,
  unverified: CircleQuestionMark,
} as const;

/** The span a tag opens: only a resume quote that Veytor found in the source (spec §7.8). */
function spanOf({ citation, evidence }: Item): CitationSpan | null {
  if (citation?.source_type !== "resume" || (evidence !== "verified" && evidence !== "relocated")) return null;
  return { page: citation.page, start: citation.start, end: citation.end };
}

/** Why the fit is what it is, criterion by criterion, with the resume quotes behind it (spec §9 S6 1 and 2). */
export function FitExplanation({
  unit,
  candidateId,
  fit,
  explanation,
  canReadResume,
}: {
  unit: string;
  candidateId: string;
  fit: FitEvaluation;
  explanation: Explanation;
  /** `candidates.read` in the unit: without it a citation is a page number only. */
  canReadResume: boolean;
}) {
  const { t } = useTranslation();
  // The offsets hold only in the parse they were cited from: a new scoring parse must not move under them.
  const [cited, setCited] = useState<{ parseId: string; span: CitationSpan } | null>(null);
  const [open, setOpen] = useState(false);
  const tag = useRef<HTMLButtonElement | null>(null);
  const names = new Map(fit.criteria.map((criterion) => [criterion.criterion_id, criterion.name]));
  const parseId = fit.resume_parse_id;
  const { status, items, provider, model } = explanation;
  // Losing the permission closes the viewer, and regaining it does not open it again.
  if (!canReadResume && cited) setCited(null);

  return (
    <section aria-labelledby="fit-explanation-title" data-testid="fit-explanation" className="space-y-3">
      <h4 id="fit-explanation-title" className="font-display text-sm font-semibold">
        {t("jobs.matching.explanation.title")}
      </h4>
      {status !== "succeeded" ? (
        <p role="status" className="text-muted-foreground text-sm" data-testid={`fit-explanation-${status}`}>
          {t(`jobs.matching.explanation.${status}`)}
        </p>
      ) : (
        <div className="bg-card space-y-3 rounded-md border p-3">
          {items.length === 0 ? (
            <p className="text-muted-foreground text-sm" data-testid="fit-explanation-empty">
              {t("jobs.matching.explanation.empty")}
            </p>
          ) : null}
          {DIMENSIONS.map((dimension) => {
            const group = items.filter((item) => item.dimension === dimension);
            if (group.length === 0) return null;
            return (
              <div key={dimension} data-testid={`fit-explanation-${dimension}`}>
                <h5 className="text-muted-foreground text-xs font-medium">
                  {t(`jobs.matching.explanation.dimensions.${dimension}`)}
                </h5>
                <ul className="divide-y">
                  {group.map((item) => {
                    const Icon = POLARITY_ICONS[item.polarity];
                    const name = names.get(item.criterion_id);
                    const span = spanOf(item);
                    const key = `${dimension}-${item.criterion_id}`;
                    return (
                      <li key={key} className="space-y-1.5 py-2 text-sm" data-testid={`fit-explanation-item-${key}`}>
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <span className="font-medium break-words" {...USER_CONTENT}>
                            {name}
                          </span>
                          <Badge variant="outline" data-polarity={item.polarity}>
                            <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
                            {t(`jobs.matching.explanation.polarity.${item.polarity}`)}
                          </Badge>
                        </div>
                        {item.statement === null ? (
                          <p className="text-muted-foreground">{t("jobs.matching.explanation.masked")}</p>
                        ) : (
                          <p className="break-words" {...USER_CONTENT}>
                            {item.statement}
                          </p>
                        )}
                        {span && parseId !== null && canReadResume ? (
                          <Button
                            size="sm"
                            variant="outline"
                            className="h-7 gap-1 font-mono text-xs tabular-nums"
                            aria-label={t("jobs.matching.explanation.cite", {
                              page: span.page,
                              criterion: name ?? "",
                              interpolation: { escapeValue: false },
                            })}
                            onClick={(event) => {
                              tag.current = event.currentTarget;
                              setCited({ parseId, span });
                              setOpen(true);
                            }}
                            data-testid={`fit-explanation-cite-${key}`}
                          >
                            <Quote size={16} strokeWidth={1.75} aria-hidden="true" />
                            {t("candidates.resume.viewer.page", { page: span.page })}
                          </Button>
                        ) : span && parseId !== null ? (
                          <p
                            className="text-muted-foreground font-mono text-xs tabular-nums"
                            data-testid={`fit-explanation-page-${key}`}
                          >
                            {t("candidates.resume.viewer.page", { page: span.page })}
                          </p>
                        ) : item.evidence === "unverified" ? (
                          <p className="text-muted-foreground text-xs" data-testid={`fit-explanation-not-found-${key}`}>
                            {t("jobs.matching.explanation.notFound")}
                          </p>
                        ) : null}
                      </li>
                    );
                  })}
                </ul>
              </div>
            );
          })}
          {provider || model ? (
            <p className="text-muted-foreground border-t pt-2 text-xs" data-testid="fit-explanation-source">
              {t("jobs.matching.explanation.source")}{" "}
              <span className="font-mono break-all">{[provider, model].filter(Boolean).join(" · ")}</span>
            </p>
          ) : null}
        </div>
      )}
      {cited && canReadResume ? (
        <ResumeViewer
          unit={unit}
          candidateId={candidateId}
          parseId={cited.parseId}
          citation={cited.span}
          returnFocus={tag}
          open={open}
          onOpenChange={setOpen}
        />
      ) : null}
    </section>
  );
}
