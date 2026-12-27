import { useEffect, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { ConsentStatusBadge } from "@/components/privacy/consent-status-badge";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { refreshActive } from "@/lib/background-reads";
import { evaluateFit, FIT_POLL_MS, type FitEvaluation, fitKey, fitQuery, WEIGHT_KEYS } from "@/lib/matching-fit";
import { assertOnline } from "@/lib/not-sent";
import { pipelineKey } from "@/lib/pipeline/api";

import { FitBadge, MicroBar } from "./fit-badge";
import { FitExplanation } from "./fit-explanation";

const SUBSCORES = {
  overall_skill: "overall_skill_sim",
  recent_skill: "recent_skill_sim",
  seniority: "seniority_fit",
} as const;

/** How many times the drawer reads for the result of "Score again": about a minute. */
const REQUESTED_READS = 20;

/** What the card shows too: a change here makes the board behind the drawer old. */
const answerOf = (fit: FitEvaluation | undefined) => fit && `${fit.status}|${fit.reason}|${fit.score}`;
/** What ends the wait for "Score again": another answer, or the same one evaluated again. */
const evaluationOf = (fit: FitEvaluation | undefined) => fit && `${answerOf(fit)}|${fit.evaluated_at}`;

/** The fit of one application in its drawer (spec §9 S5 AC 6). */
export function FitBreakdown({
  unit,
  candidateId,
  applicationId,
  canManage,
  canReadCandidate,
}: {
  unit: string;
  candidateId: string;
  applicationId: string;
  canManage: boolean;
  canReadCandidate: boolean;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const fit = useQuery(fitQuery(unit, applicationId));
  const answer = answerOf(fit.data);
  // A board refresh resets the fit before it reads it again, and a read can fail. The last
  // explanation stays mounted, hidden, so a resume opened from a citation stays open. A refused read
  // removes it: this viewer may no longer see it.
  const refused = isApiError(fit.error) && [401, 403, 404].includes(fit.error.status);
  const [last, setLast] = useState(fit.data);
  const latest = refused ? undefined : fit.isError ? last : (fit.data ?? last);
  if (latest !== last) setLast(latest);
  const cited = refused ? undefined : (fit.data ?? last);
  // The wait for "Score again": the request only enqueues, so the drawer reads until the evaluation
  // at that time changes. `from` is null while no read has given it yet.
  const [requested, setRequested] = useState<{ from: string | null } | null>(null);
  const evaluation = evaluationOf(fit.data);
  const awaiting = requested !== null && (requested.from === null || evaluation === requested.from);
  // Outside the effect: a board poll resets the fit, which restarts the effect but not the count.
  const requestedReads = useRef(0);
  // The attempt that was sent, with the evaluation shown when it started: the answer, or its loss, may
  // arrive after the result. Null while nothing was sent.
  const sent = useRef<{ from: string | null } | null>(null);
  const awaitResult = () => {
    requestedReads.current = 0;
    // Nothing was shown at the start when the first read was still open: then what is shown now counts,
    // and with nothing shown yet, what the next read brings.
    setRequested({ from: sent.current?.from ?? evaluationOf(cited) ?? null });
    return client.invalidateQueries({ queryKey: pipelineKey(unit) });
  };
  // A request whose answer was lost stays unconfirmed through a later offline attempt, until a result arrives.
  const lost = useRef<unknown>(undefined);
  const evaluate = useMutation({
    mutationFn: async () => {
      sent.current = null;
      assertOnline(lost.current);
      sent.current = { from: evaluationOf(cited) ?? null };
      return evaluateFit(unit, applicationId);
    },
    onSuccess: () => {
      lost.current = undefined;
      return awaitResult();
    },
    // A lost answer may follow a queued evaluation (ADR 0022 §4), so its result is awaited too.
    // Not returned: the message must show while the drawer reads, not after.
    onError: (error) => {
      // An offline attempt throws the earlier lost answer again, and starts no other wait.
      if (!sent.current || !isWriteOutcomeUnknown(error)) return;
      lost.current = error;
      void awaitResult();
    },
  });
  const unconfirmed = isWriteOutcomeUnknown(evaluate.error);
  const evaluating = evaluate.isPending;
  const resetEvaluate = evaluate.reset;
  useEffect(() => {
    // Not while the attempt settles: its error, which this removes, is not there yet.
    if (evaluating || requested === null || evaluation === undefined || evaluation === requested.from) return;
    if (requested.from === null) {
      setRequested({ from: evaluation });
      return;
    }
    setRequested(null);
    lost.current = undefined;
    if (unconfirmed) resetEvaluate();
  }, [evaluating, requested, evaluation, unconfirmed, resetEvaluate]);

  // Automatic reads go through `refreshActive`, which marks them so they never extend the session.
  // The explanation is written after the score, so it can still be pending on a scored fit.
  const pending = fit.data?.status === "pending" || fit.data?.explanation?.status === "pending";
  useEffect(() => {
    if (!pending && !awaiting) return;
    const timer = setInterval(() => {
      const key = fitKey(unit, applicationId);
      if (client.isFetching({ queryKey: key })) return;
      if (awaiting && ++requestedReads.current >= REQUESTED_READS) setRequested(null);
      void refreshActive(client, key).catch(() => undefined);
    }, FIT_POLL_MS);
    return () => clearInterval(timer);
  }, [client, unit, applicationId, pending, awaiting]);

  // An evaluation records no board event, so the card is read again from here.
  const shown = useRef(answer);
  useEffect(() => {
    if (answer === undefined || answer === shown.current) return;
    const first = shown.current === undefined;
    shown.current = answer;
    if (first) return;
    for (const part of ["board", "column"]) {
      void refreshActive(client, [...pipelineKey(unit), part]).catch(() => undefined);
    }
  }, [client, unit, answer]);

  return (
    <section aria-labelledby="application-fit-title" data-testid="application-fit" className="space-y-3">
      <div className="flex items-center justify-between gap-2">
        <h3 id="application-fit-title" className="font-display text-sm font-semibold">
          {t("jobs.matching.breakdown.title")}
        </h3>
        {canManage ? (
          <Button
            size="sm"
            variant="outline"
            disabled={evaluate.isPending || awaiting}
            onClick={() => evaluate.mutate()}
            data-testid="application-fit-evaluate"
          >
            {t("jobs.matching.breakdown.evaluate")}
          </Button>
        ) : null}
      </div>
      {awaiting && !unconfirmed ? (
        <p role="status" className="text-muted-foreground text-sm" data-testid="application-fit-requested">
          {t("jobs.matching.breakdown.requested")}
        </p>
      ) : null}
      {evaluate.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="application-fit-evaluate-error">
          {t(
            unconfirmed
              ? "jobs.matching.breakdown.evaluateUnconfirmed"
              : isApiError(evaluate.error) && evaluate.error.type.endsWith(":consent-required")
                ? "jobs.matching.breakdown.consentRequired"
                : "jobs.matching.breakdown.evaluateFailed",
          )}
        </p>
      ) : null}
      {fit.isPending ? (
        <QueryLoading testId="application-fit-loading" label={t("jobs.matching.breakdown.loading")} />
      ) : fit.isError ? (
        <QueryError
          error={fit.error}
          testId="application-fit-error"
          message={t("jobs.matching.breakdown.loadFailed")}
          retryLabel={t("jobs.matching.retry")}
          onRetry={() => void fit.refetch()}
        />
      ) : (
        <Breakdown fit={fit.data} />
      )}
      {cited?.explanation ? (
        <div hidden={!fit.data || fit.isError}>
          <FitExplanation
            unit={unit}
            candidateId={candidateId}
            fit={cited}
            explanation={cited.explanation}
            canReadResume={canReadCandidate}
          />
        </div>
      ) : null}
    </section>
  );
}

function Breakdown({ fit }: { fit: FitEvaluation }) {
  const { t, i18n } = useTranslation();
  const percent = new Intl.NumberFormat(i18n.language, { style: "percent", maximumFractionDigits: 1 });
  const share = (perMille: number) => percent.format(perMille / 1000);
  const scored = fit.status === "scored";
  const subscores = scored ? fit.subscores : null;
  return (
    <div className="bg-card space-y-3 rounded-md border p-3">
      {/* Consent is visible on every AI-scored candidate. */}
      <div className="flex flex-wrap items-center gap-2">
        <FitBadge fit={fit} testId="application-fit-score" />
        {scored ? (
          <span className="text-muted-foreground flex items-center gap-1 text-xs">
            {t("jobs.matching.consent")}
            <ConsentStatusBadge status="active" testId="application-fit-consent" />
          </span>
        ) : null}
      </div>
      {subscores && fit.settings ? (
        <dl className="space-y-2">
          {WEIGHT_KEYS.map((key) => {
            const value = subscores[SUBSCORES[key]];
            return (
              <div key={key} className="space-y-1" data-testid={`application-fit-${key}`}>
                <div className="flex items-baseline justify-between gap-2 text-sm">
                  <dt>{t(`jobs.matching.components.${key}`)}</dt>
                  <dd className="font-mono text-xs tabular-nums">
                    {value === null ? t("jobs.matching.breakdown.unused") : share(value)}
                    <span className="text-muted-foreground">
                      {" · "}
                      {t("jobs.matching.breakdown.weight", { weight: fit.settings?.weights[key] })}
                    </span>
                  </dd>
                </div>
                <MicroBar perMille={value ?? 0} />
              </div>
            );
          })}
        </dl>
      ) : null}
      {scored && fit.criteria.length > 0 ? (
        <ul className="divide-y border-t">
          {fit.criteria.map((criterion) => (
            <li
              key={criterion.criterion_id}
              className="space-y-1 py-2 text-sm"
              data-testid={`application-fit-criterion-${criterion.criterion_id}`}
            >
              <div className="flex flex-wrap items-baseline justify-between gap-2">
                <span className="font-medium break-words" {...USER_CONTENT}>
                  {criterion.name}
                </span>
                <span className="text-muted-foreground text-xs">
                  {criterion.must_have ? `${t("jobs.matching.breakdown.mustHave")} · ` : ""}
                  {t("jobs.matching.breakdown.weight", { weight: criterion.weight })}
                </span>
              </div>
              <dl className="grid grid-cols-2 gap-x-3 gap-y-1 text-xs">
                <Fact label={t("jobs.matching.breakdown.similarity")}>{share(criterion.similarity)}</Fact>
                <Fact label={t("jobs.matching.breakdown.bestSkill")} userContent>
                  {criterion.best_skill}
                </Fact>
                <Fact label={t("jobs.matching.breakdown.bestRecentSkill")} userContent>
                  {criterion.best_recent_skill}
                </Fact>
                <Fact label={t("jobs.matching.breakdown.monthsSinceUse")}>{criterion.months_since_used}</Fact>
                <Fact label={t("jobs.matching.breakdown.recencyFactor")}>{share(criterion.recency_factor)}</Fact>
              </dl>
            </li>
          ))}
        </ul>
      ) : null}
      {fit.distance ? (
        <p className="text-sm" data-testid="application-fit-distance">
          {t("jobs.matching.breakdown.distance")}{" "}
          <span className="font-mono text-xs tabular-nums">
            {new Intl.NumberFormat(i18n.language, {
              style: "unit",
              unit: fit.distance.unit === "km" ? "kilometer" : "mile",
              minimumFractionDigits: 1,
            }).format(fit.distance.value)}
          </span>
        </p>
      ) : null}
    </div>
  );
}

function Fact({
  label,
  userContent,
  children,
}: {
  label: string;
  userContent?: boolean;
  children: string | number | null;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex min-w-0 flex-col">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="font-mono break-words tabular-nums" {...(userContent && children !== null ? USER_CONTENT : {})}>
        {children ?? t("jobs.matching.breakdown.none")}
      </dd>
    </div>
  );
}
