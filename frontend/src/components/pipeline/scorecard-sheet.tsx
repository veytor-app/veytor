import { createContext, useContext, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { Lock } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { Textarea } from "@/components/ui/textarea";
import { useMe } from "@/lib/access";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { pipelineKey } from "@/lib/pipeline/api";
import {
  type ApplicationScorecards,
  differs,
  mergeStages,
  NOT_ASSESSED,
  type PanelMember,
  type RatingChoice,
  type RatingDraft,
  RECOMMENDATIONS,
  type Recommendation,
  type ScorecardAttribute,
  type StageScorecards,
  scorecardRequestsKey,
  scorecardsKey,
  scorecardsQuery,
  submitScorecard,
  typedAttributes,
  type VisibleSubmission,
} from "@/lib/pipeline/scorecards";
import { bindToIdentity } from "@/lib/session";

import { scorecardError } from "./labels";
import { RecordedInterviews } from "./recorded-interviews";

const RATING_NOTE_LIMIT = 1000;
const NOTES_LIMIT = 10000;

export function ScorecardSheet({
  unit,
  applicationId,
  stageId,
  stageLabel,
  close,
  restoreFocus,
  initialDraft,
  onSubmitDenied,
}: {
  unit: string;
  applicationId: string;
  stageId: string;
  stageLabel: string;
  close: () => void;
  restoreFocus?: () => void;
  initialDraft?: Record<string, RatingDraft>;
  onSubmitDenied?: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Sheet
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <SheetContent
        closeLabel={t("pipeline.close")}
        closeTestId="scorecard-close"
        className="w-full overflow-y-auto sm:max-w-xl"
        data-testid="scorecard-sheet"
        onCloseAutoFocus={(event) => {
          if (!restoreFocus) return;
          event.preventDefault();
          restoreFocus();
        }}
      >
        <SheetHeader>
          <SheetTitle className="font-display">{t("pipeline.scorecards.title")}</SheetTitle>
          <SheetDescription>{stageLabel}</SheetDescription>
        </SheetHeader>
        <ScorecardBody
          unit={unit}
          applicationId={applicationId}
          stageId={stageId}
          initialDraft={initialDraft}
          onSubmitDenied={onSubmitDenied}
        />
      </SheetContent>
    </Sheet>
  );
}

function ScorecardBody({
  unit,
  applicationId,
  stageId,
  initialDraft,
  onSubmitDenied,
}: {
  unit: string;
  applicationId: string;
  stageId: string;
  initialDraft?: Record<string, RatingDraft>;
  onSubmitDenied?: () => void;
}) {
  const { t } = useTranslation();
  const scorecards = useQuery(scorecardsQuery(unit, applicationId));
  if (scorecards.isPending) return <QueryLoading testId="scorecard-loading" label={t("pipeline.loading")} />;
  // A failed read after a submit keeps the form and its message; only a refused read replaces them.
  const refused = isApiError(scorecards.error) && [401, 403, 404].includes(scorecards.error.status);
  if (scorecards.isError && (!scorecards.data || refused)) {
    return (
      <QueryError
        error={scorecards.error}
        testId="scorecard-error"
        message={scorecardError(t, scorecards.error)}
        retryLabel={t("pipeline.retry")}
        onRetry={() => void scorecards.refetch()}
      />
    );
  }
  const entry = scorecards.data.stages.find((stage) => stage.stage_id === stageId);
  if (!entry) {
    return (
      <p className="text-muted-foreground px-6 text-sm" data-testid="scorecard-unavailable">
        {t("pipeline.scorecards.unavailable")}
      </p>
    );
  }
  return (
    <StageScorecardView
      unit={unit}
      data={scorecards.data}
      entry={entry}
      initialDraft={initialDraft}
      onSubmitDenied={onSubmitDenied}
    />
  );
}

function StageScorecardView({
  unit,
  data,
  entry,
  initialDraft,
  onSubmitDenied,
}: {
  unit: string;
  data: ApplicationScorecards;
  entry: StageScorecards;
  initialDraft?: Record<string, RatingDraft>;
  onSubmitDenied?: () => void;
}) {
  const { t } = useTranslation();
  const me = useMe();
  const own = entry.panel.find(({ user }) => user.id === me?.user?.id);
  const owing = own?.status === "requested";
  // Held here, not in the form: what was typed outlives the form when another tab submitted first.
  const local = useScorecardDraft(initialDraft);
  const drawer = useContext(DrawerDraft);
  const draft = drawer?.open === entry.stage_id ? drawer : local;
  const stored = entry.submissions.find(({ interviewer }) => interviewer.id === me?.user?.id);
  return (
    <div className="space-y-6 px-6 pb-6" data-testid="scorecard-stage" data-locked={entry.locked}>
      {own && !drawer && !initialDraft && (
        <RecordedInterviews
          unit={unit}
          applicationId={data.application_id}
          jobId={data.job.id}
          stageId={entry.stage_id}
          candidateId={data.candidate.id}
          scorecards={data}
        />
      )}
      <div>
        <h3 className="font-display text-lg font-semibold break-words">
          <bdi {...USER_CONTENT}>{data.candidate.full_name ?? t("pipeline.maskedCandidate")}</bdi>
        </h3>
        <p className="text-muted-foreground text-sm">
          <bdi {...USER_CONTENT}>{data.job.title}</bdi>
        </p>
      </div>
      <PanelList panel={entry.panel} />
      {owing && (
        <p
          className="bg-muted text-muted-foreground flex items-start gap-2 rounded-md border p-3 text-sm"
          data-testid="scorecard-lock-notice"
        >
          <Lock className="mt-0.5 shrink-0" size={16} strokeWidth={1.75} aria-hidden />
          {t("pipeline.scorecards.lockNotice")}
        </p>
      )}
      {owing &&
        (entry.template ? (
          <ScorecardForm
            key={entry.stage_id}
            draft={draft}
            onSubmitDenied={onSubmitDenied}
            unit={unit}
            applicationId={data.application_id}
            stageId={entry.stage_id}
            attributes={entry.template.attributes}
          />
        ) : (
          <p className="text-muted-foreground text-sm" data-testid="scorecard-no-template">
            {t("pipeline.scorecards.noTemplate")}
          </p>
        ))}
      {stored && differs(draft, stored) && <UnsavedDraft draft={draft} attributes={stored.template_snapshot} />}
      {!owing && <SubmissionList submissions={entry.submissions} />}
    </div>
  );
}

export function PanelList({ panel }: { panel: PanelMember[] }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  return (
    <div>
      <h3 className="font-display mb-2 text-base font-semibold">{t("pipeline.scorecards.panel")}</h3>
      {panel.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="scorecard-panel-empty">
          {t("pipeline.scorecards.panelEmpty")}
        </p>
      ) : (
        <ul className="bg-card divide-y shadow-card rounded-xl border" data-testid="scorecard-panel">
          {panel.map(({ user, status, submitted_at }) => (
            <li
              key={user.id}
              className="flex flex-wrap items-center justify-between gap-2 p-3 text-sm"
              data-testid={`scorecard-panel-member-${user.id}`}
              data-status={status}
            >
              <span className="min-w-0 break-words">
                <bdi {...USER_CONTENT}>{user.name}</bdi>
              </span>
              <span className="flex items-center gap-2">
                {submitted_at && (
                  <time dateTime={submitted_at} className="text-muted-foreground text-xs tabular-nums">
                    {formatDate(submitted_at)}
                  </time>
                )}
                <Badge variant={status === "submitted" ? "default" : "outline"}>
                  {t(`pipeline.scorecards.status.${status}`)}
                </Badge>
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function SubmissionList({ submissions }: { submissions: VisibleSubmission[] }) {
  const { t } = useTranslation();
  return (
    <div className="space-y-3">
      <h3 className="font-display text-base font-semibold">{t("pipeline.scorecards.submitted")}</h3>
      {submissions.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="scorecard-none">
          {t("pipeline.scorecards.none")}
        </p>
      ) : (
        submissions.map((submission) => <SubmissionCard key={submission.id} submission={submission} />)
      )}
    </div>
  );
}

function SubmissionCard({ submission }: { submission: VisibleSubmission }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  return (
    <article
      className="bg-card space-y-3 shadow-card rounded-xl border p-3"
      data-testid={`scorecard-submission-${submission.interviewer.id}`}
    >
      <header className="flex flex-wrap items-center justify-between gap-2">
        <h4 className="min-w-0 text-sm font-semibold break-words">
          <bdi {...USER_CONTENT}>{submission.interviewer.name}</bdi>
        </h4>
        <Badge variant="secondary" data-testid="scorecard-recommendation">
          {t(`pipeline.scorecards.rating.${submission.recommendation}`)}
        </Badge>
      </header>
      <time dateTime={submission.submitted_at} className="text-muted-foreground block text-xs tabular-nums">
        {formatDate(submission.submitted_at)}
      </time>
      <ul className="divide-y text-sm">
        {submission.template_snapshot.map((attribute) => {
          const rating = submission.ratings.find(({ attribute_id }) => attribute_id === attribute.id);
          return (
            <li key={attribute.id} className="flex flex-col gap-1 py-2" data-testid="scorecard-rating">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="min-w-0 break-words">
                  <bdi {...USER_CONTENT}>{attribute.name}</bdi>
                </span>
                <span className="font-medium">{t(`pipeline.scorecards.rating.${rating?.rating ?? NOT_ASSESSED}`)}</span>
              </div>
              {rating?.note && (
                <p className="text-muted-foreground break-words whitespace-pre-wrap">
                  <bdi {...USER_CONTENT}>{rating.note}</bdi>
                </p>
              )}
            </li>
          );
        })}
      </ul>
      {submission.notes && (
        <p className="text-sm break-words whitespace-pre-wrap" data-testid="scorecard-notes">
          <bdi {...USER_CONTENT}>{submission.notes}</bdi>
        </p>
      )}
    </article>
  );
}

/** What was typed after, or beside, the scorecard that is stored: shown so that it can be copied. */
function UnsavedDraft({ draft, attributes }: { draft: ScorecardDraft; attributes: ScorecardAttribute[] }) {
  const { t } = useTranslation();
  return (
    <section role="alert" className="space-y-2 rounded-md border p-3 text-sm" data-testid="scorecard-unsaved">
      <p className="text-destructive font-medium">{t("pipeline.scorecards.unsaved")}</p>
      {draft.recommendation && (
        <p>
          {t("pipeline.scorecards.recommendation")}: {t(`pipeline.scorecards.rating.${draft.recommendation}`)}
        </p>
      )}
      <ul className="space-y-1">
        {typedAttributes(attributes, draft.drafts).map(({ id, name }) => {
          const typed = draft.drafts[id];
          if (!typed) return null;
          return (
            <li key={id} className="break-words whitespace-pre-wrap">
              <bdi {...USER_CONTENT}>{name}</bdi>
              {typed.rating && `: ${t(`pipeline.scorecards.rating.${typed.rating}`)}`}
              {typed.note.trim() && (
                <p className="text-muted-foreground">
                  <bdi {...USER_CONTENT}>{typed.note}</bdi>
                </p>
              )}
            </li>
          );
        })}
      </ul>
      {draft.notes.trim() && (
        <p className="break-words whitespace-pre-wrap">
          <bdi {...USER_CONTENT}>{draft.notes}</bdi>
        </p>
      )}
    </section>
  );
}

function ChoiceGroup({
  legend,
  name,
  value,
  options,
  disabled,
  testId,
  onChange,
}: {
  legend: string;
  name: string;
  value: RatingChoice | undefined;
  options: RatingChoice[];
  disabled: boolean;
  testId: string;
  onChange: (value: RatingChoice) => void;
}) {
  const { t } = useTranslation();
  return (
    <fieldset className="min-w-0" disabled={disabled}>
      <legend className="mb-1 text-sm font-medium break-words">{legend}</legend>
      <div className="flex flex-wrap gap-1">
        {options.map((option) => (
          <label
            key={option}
            data-testid={`${testId}-${option}`}
            className="border-input bg-background has-checked:bg-primary has-checked:text-primary-foreground has-checked:border-primary has-focus-visible:ring-ring/50 has-focus-visible:border-ring hover:bg-secondary has-checked:hover:bg-primary has-disabled:opacity-50 inline-flex min-h-9 cursor-pointer items-center rounded-md border px-3 text-sm transition-colors has-focus-visible:ring-[3px]"
          >
            <input
              type="radio"
              className="sr-only"
              name={name}
              value={option}
              checked={value === option}
              onChange={() => onChange(option)}
            />
            {t(`pipeline.scorecards.rating.${option}`)}
          </label>
        ))}
      </div>
    </fieldset>
  );
}

// Only local input survives a server snapshot reset. The application drawer
// owns this state and is keyed by viewer, organization, unit and application.
export function useScorecardDraft(initialDraft: Record<string, RatingDraft> = {}) {
  const [open, setOpen] = useState<string>();
  const [drafts, setDrafts] = useState<Record<string, RatingDraft>>(initialDraft);
  const [recommendation, setRecommendation] = useState<Recommendation>();
  const [notes, setNotes] = useState("");
  return { open, setOpen, drafts, setDrafts, recommendation, setRecommendation, notes, setNotes };
}
type ScorecardDraft = ReturnType<typeof useScorecardDraft>;
export const DrawerDraft = createContext<ScorecardDraft | null>(null);

function ScorecardForm({
  unit,
  applicationId,
  stageId,
  attributes,
  draft,
  onSubmitDenied,
}: {
  unit: string;
  applicationId: string;
  stageId: string;
  attributes: ScorecardAttribute[];
  draft: ScorecardDraft;
  onSubmitDenied?: () => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const { drafts, setDrafts, recommendation, setRecommendation, notes, setNotes } = draft;
  const [confirming, setConfirming] = useState(false);
  const [sameIdentity] = useState(() => bindToIdentity());
  const mutation = useMutation({
    networkMode: "always",
    mutationFn: async () => {
      const result = await submitScorecard(unit, applicationId, stageId, {
        recommendation: recommendation as Recommendation,
        notes: notes.trim() || null,
        ratings: attributes.map(({ id }) => {
          const draft = drafts[id];
          const rating = draft?.rating && draft.rating !== NOT_ASSESSED ? draft.rating : null;
          return { attribute_id: id, rating, note: draft?.note.trim() || null };
        }),
      });
      sameIdentity(() => {
        client.setQueryData(scorecardsKey(unit, applicationId), (previous: ApplicationScorecards | undefined) =>
          mergeStages(previous, result),
        );
        setConfirming(false);
        void client.invalidateQueries({ queryKey: pipelineKey(unit), refetchType: "inactive" });
        void client.invalidateQueries({ queryKey: scorecardRequestsKey(unit) });
      });
    },
    onError: (error) =>
      sameIdentity(() => {
        setConfirming(false);
        if (isApiError(error) && error.status === 403) onSubmitDenied?.();
        const unknown = isWriteOutcomeUnknown(error);
        if (unknown || (isApiError(error) && [401, 403, 404, 409, 410].includes(error.status))) {
          void client.invalidateQueries({ queryKey: scorecardsKey(unit, applicationId) });
        }
        if (unknown) {
          void client.invalidateQueries({ queryKey: pipelineKey(unit), refetchType: "inactive" });
          void client.invalidateQueries({ queryKey: scorecardRequestsKey(unit) });
        }
      }),
  });
  const change = ({ id, name }: ScorecardAttribute, patch: Partial<RatingDraft>) =>
    setDrafts((previous) => ({ ...previous, [id]: { rating: undefined, note: "", ...previous[id], name, ...patch } }));
  const busy = mutation.isPending;
  const tooLong = Object.values(drafts).some(({ note }) => note.length > RATING_NOTE_LIMIT);
  return (
    <form
      className="space-y-4"
      data-testid="scorecard-form"
      onSubmit={(event) => {
        event.preventDefault();
        if (recommendation && !busy && !tooLong) setConfirming(true);
      }}
    >
      <h3 className="font-display text-base font-semibold">{t("pipeline.scorecards.yourScorecard")}</h3>
      {attributes.map((attribute) => (
        <div
          key={attribute.id}
          className="bg-card space-y-2 shadow-card rounded-xl border p-3"
          data-testid="scorecard-attribute"
        >
          <ChoiceGroup
            legend={attribute.name}
            name={`rating-${attribute.id}`}
            value={drafts[attribute.id]?.rating}
            options={[...RECOMMENDATIONS, NOT_ASSESSED]}
            disabled={busy}
            testId={`scorecard-rating-${attribute.id}`}
            onChange={(rating) => change(attribute, { rating })}
          />
          {attribute.description && (
            <p className="text-muted-foreground text-xs break-words">
              <bdi {...USER_CONTENT}>{attribute.description}</bdi>
            </p>
          )}
          {(drafts[attribute.id]?.note.length ?? 0) > RATING_NOTE_LIMIT && (
            <p role="alert" className="text-destructive">
              {t("interviews.recorded.synthesis.longNote", { limit: RATING_NOTE_LIMIT })}
            </p>
          )}
          <Input
            aria-label={t("pipeline.scorecards.attributeNote", { attribute: attribute.name })}
            data-testid={`scorecard-note-${attribute.id}`}
            placeholder={t("pipeline.scorecards.notePlaceholder")}
            maxLength={RATING_NOTE_LIMIT}
            disabled={busy}
            value={drafts[attribute.id]?.note ?? ""}
            onChange={(event) => change(attribute, { note: event.target.value })}
          />
        </div>
      ))}
      <ChoiceGroup
        legend={t("pipeline.scorecards.recommendation")}
        name="recommendation"
        value={recommendation}
        options={RECOMMENDATIONS}
        disabled={busy}
        testId="scorecard-recommendation-choice"
        onChange={(value) => setRecommendation(value === NOT_ASSESSED ? undefined : value)}
      />
      <div className="grid gap-1">
        <label htmlFor="scorecard-notes-input" className="text-sm font-medium">
          {t("pipeline.scorecards.notes")}
        </label>
        <Textarea
          id="scorecard-notes-input"
          data-testid="scorecard-notes-input"
          maxLength={NOTES_LIMIT}
          disabled={busy}
          value={notes}
          onChange={(event) => setNotes(event.target.value)}
        />
      </div>
      {mutation.error && !confirming && (
        <p role="alert" className="text-destructive text-sm" data-testid="scorecard-submit-error">
          {isWriteOutcomeUnknown(mutation.error)
            ? t("pipeline.scorecards.error.unconfirmed")
            : scorecardError(t, mutation.error)}
        </p>
      )}
      <Button type="submit" disabled={!recommendation || busy || tooLong} data-testid="scorecard-submit">
        {t("pipeline.scorecards.submit")}
      </Button>
      <AlertDialog open={confirming} onOpenChange={(open) => !busy && setConfirming(open)}>
        <AlertDialogContent data-testid="scorecard-confirm-dialog">
          <AlertDialogHeader>
            <AlertDialogTitle className="font-display">{t("pipeline.scorecards.confirmTitle")}</AlertDialogTitle>
            <AlertDialogDescription>{t("pipeline.scorecards.confirmDescription")}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={busy} data-testid="scorecard-confirm-cancel">
              {t("pipeline.cancel")}
            </AlertDialogCancel>
            <AlertDialogAction
              disabled={busy}
              data-testid="scorecard-confirm"
              onClick={(event) => {
                event.preventDefault();
                mutation.mutate();
              }}
            >
              {t("pipeline.scorecards.confirm")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </form>
  );
}
