import { useEffect, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { Lock } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { ConsentStatusBadge } from "@/components/privacy/consent-status-badge";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { hasUnitPermission, useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { pollActive } from "@/lib/background-reads";
import { stagesQuery } from "@/lib/pipeline/api";
import type { ApplicationScorecards } from "@/lib/pipeline/scorecards";
import {
  type Interview,
  interviewError,
  listKey,
  recheckInterview,
  requestSynthesis,
  scorecardDraft,
  synthesisKey,
} from "@/lib/recorded-interviews";
import { bindToIdentity } from "@/lib/session";

import { stageName } from "./labels";
import { ScorecardSheet } from "./scorecard-sheet";

type Schema = components["schemas"];

export function InterviewSynthesis({
  unit,
  interview,
  synthesis,
  status,
  panel,
  canRequest,
  jump,
  segments,
  timestamp,
}: {
  unit: string;
  interview: Interview;
  status: Schema["ConsentStatusBody"] | undefined;
  synthesis: Schema["InterviewSynthesis"] | Schema["LockedSynthesis"] | undefined;
  panel: ApplicationScorecards | undefined;
  canRequest: boolean;
  jump: (citation: Schema["InterviewCitation"]) => void;
  segments: Schema["Segment"][];
  timestamp: (ms: number) => string;
}) {
  const { t } = useTranslation();
  const me = useMe();
  const client = useQueryClient();
  const [open, setOpen] = useState(false);
  const { id, application_id, stage_id } = interview;
  const locked = synthesis && "locked" in synthesis;
  const data = synthesis && "status" in synthesis ? synthesis : undefined;
  const [sameIdentity] = useState(() => bindToIdentity());
  const request = useMutation({
    networkMode: "always",
    mutationFn: async () => {
      await requestSynthesis(unit, id);
      sameIdentity(() => {
        // Only a new detail GET can authorize the interview after a delayed write.
        void recheckInterview(client, unit, id);
        void client.invalidateQueries({ queryKey: listKey(unit, application_id) });
      });
    },
    onError: (error) =>
      sameIdentity(() => {
        if (
          isApiError(error) &&
          ([401, 403, 404, 410].includes(error.status) || error.type === "urn:talvoro:problem:consent-required")
        ) {
          void recheckInterview(client, unit, id);
        }
      }),
  });
  const pending = data?.status === "pending";
  useEffect(() => {
    if (pending) return pollActive(client, synthesisKey(unit, id), 2000);
  }, [client, unit, id, pending]);

  const stage = panel?.stages.find((row) => row.stage_id === stage_id);
  const completed = data?.status === "completed" && !request.isPending && !request.isError;
  const draft = completed && data ? scorecardDraft(data, stage, me?.user?.id) : undefined;
  const stages = useQuery({
    ...stagesQuery(unit, panel?.job.id ?? ""),
    enabled: !!draft && hasUnitPermission(me, unit, "jobs.read"),
  });
  const label = stages.data?.items.find((row) => row.id === stage_id);
  useEffect(() => {
    if (!draft) setOpen(false);
  }, [draft]);
  const byId = new Map(segments.map((segment) => [segment.segment_id, segment]));

  return (
    <section className="bg-card shadow-card min-w-0 space-y-4 rounded-xl border p-4" data-testid="interview-synthesis">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="font-display text-xl font-semibold">{t("interviews.recorded.synthesis.title")}</h2>
        {canRequest && !locked && (
          <Button
            variant="outline"
            size="sm"
            disabled={pending || request.isPending}
            data-testid="interview-request-synthesis"
            onClick={() => request.mutate()}
          >
            {t("interviews.recorded.synthesis.request")}
          </Button>
        )}
      </div>
      {locked ? (
        <p className="flex items-start gap-2 text-muted-foreground" data-testid="interview-synthesis-locked">
          <Lock size={16} strokeWidth={1.75} className="shrink-0" aria-hidden />
          {t("interviews.recorded.synthesis.locked")}
        </p>
      ) : (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <span>{t("interviews.recorded.consent")}</span>
            {status ? (
              <ConsentStatusBadge status={status} testId="interview-synthesis-consent" />
            ) : (
              <span data-testid="interview-synthesis-consent-unverified">{t("interviews.recorded.unverified")}</span>
            )}
          </div>
          {request.isError && (
            <p role="alert" className="text-destructive">
              {interviewError(t, request.error)}
            </p>
          )}
          {!completed && !request.isError && (
            <p role="status" data-testid="interview-synthesis-status">
              {t(
                `interviews.recorded.synthesis.${request.isPending ? "pending" : !data || data.status === "completed" ? "empty" : data.status}`,
              )}
            </p>
          )}
          {completed && data && (
            <>
              <p className="text-muted-foreground" data-testid="interview-synthesis-disclaimer">
                {t("interviews.recorded.synthesis.disclaimer")}
                {data.truncated && <> {t("interviews.recorded.synthesis.truncated")}</>}
              </p>
              {draft && (
                <Button variant="outline" data-testid="interview-use-draft" onClick={() => setOpen(true)}>
                  {t("interviews.recorded.synthesis.draft")}
                </Button>
              )}
              {data.template.map((attribute) => {
                const item = data.items?.find((row) => row.attribute_id === attribute.id);
                return (
                  <article
                    key={attribute.id}
                    className="space-y-2 border-t pt-4"
                    data-testid={`synthesis-attribute-${attribute.id}`}
                  >
                    <h3 className="font-display font-semibold break-words">
                      <bdi {...USER_CONTENT}>{attribute.name}</bdi>
                    </h3>
                    <p>
                      {t("interviews.recorded.synthesis.rating")}{" "}
                      <Badge variant="secondary">
                        {item?.suggested_rating
                          ? t(`pipeline.scorecards.rating.${item.suggested_rating}`)
                          : t("interviews.recorded.synthesis.unrated")}
                      </Badge>
                    </p>
                    {item?.evidence.map((evidence, index) => (
                      <div key={JSON.stringify(evidence)} className="space-y-2">
                        <Badge variant="outline">{t(`interviews.recorded.synthesis.${evidence.polarity}`)}</Badge>
                        <p {...USER_CONTENT} className="break-words">
                          {evidence.statement}
                        </p>
                        {evidence.citations.map((citation, position) => {
                          const segment = byId.get(citation.segment_id);
                          if (
                            segment?.speaker !== "candidate" ||
                            segment.start_ms !== citation.start_ms ||
                            segment.end_ms !== citation.end_ms ||
                            !segment.text.includes(citation.quote)
                          )
                            return null;
                          return (
                            <a
                              key={JSON.stringify(citation)}
                              href={`#segment-${citation.segment_id}`}
                              className="block break-words text-primary underline underline-offset-4"
                              data-testid={`interview-citation-${attribute.id}-${citation.segment_id}-${index}-${position}`}
                              onClick={(event) => {
                                event.preventDefault();
                                jump(citation);
                              }}
                            >
                              <span className="tabular-nums">{timestamp(citation.start_ms)}</span>{" "}
                              <bdi {...USER_CONTENT}>{citation.quote}</bdi>
                            </a>
                          );
                        })}
                      </div>
                    ))}
                  </article>
                );
              })}
              {draft && open && (
                <ScorecardSheet
                  unit={unit}
                  applicationId={application_id}
                  stageId={stage_id}
                  initialDraft={draft}
                  onSubmitDenied={() => void recheckInterview(client, unit, id)}
                  stageLabel={stageName(t, label)}
                  close={() => setOpen(false)}
                />
              )}
            </>
          )}
        </>
      )}
    </section>
  );
}
