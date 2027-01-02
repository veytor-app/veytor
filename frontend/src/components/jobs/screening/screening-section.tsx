import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { Plus } from "lucide-react";
import { FormProvider, useFieldArray, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FormAlert } from "@/components/forms/form-alert";
import {
  LeaveDialog,
  type UnitSwitch,
  type UnsavedInUnit,
  useLeaveGuard,
  useReportUnsaved,
} from "@/components/shell/leave-guard";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { type Job, jobQueryOptions } from "@/lib/jobs/api";
import { onlineWrites } from "@/lib/not-sent";
import {
  emptyQuestion,
  findingsByText,
  holdsTexts,
  MAX_QUESTIONS,
  type ScreeningFormValues,
  type ScreeningQuestionSet,
  saveScreeningQuestions,
  screeningBody,
  screeningFailureKey,
  screeningFormValues,
  screeningQuestionsQueryOptions,
} from "@/lib/screening-questions";

import { EditorSection, EmptyList, ListError, useErrorText } from "../form-controls";
import { QuestionFields, useMoveFocus } from "./question-fields";
import { applyScreeningErrors } from "./screening-errors";

type Props = {
  unitId: string;
  job: Job;
  onUnsavedChange: (unsaved: UnsavedInUnit | null) => void;
  unitSwitch: UnitSwitch | null;
};

/** The job's screening questions (spec §9 S5 AC 2). The caller renders it for `jobs.manage` only. */
export function ScreeningSection(props: Props & { onRefused: () => void }) {
  const { t } = useTranslation();
  // The questions are read when asked for: most visits to a job are not about screening.
  const [open, setOpen] = useState(false);

  if (open) return <ScreeningLoader {...props} />;
  return (
    <EditorSection
      testId="job-screening"
      title={t("jobs.screening.title")}
      description={t("jobs.screening.hint")}
      actions={
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => setOpen(true)}
          data-testid="job-screening-open"
        >
          {t("jobs.screening.open")}
        </Button>
      }
    />
  );
}

/**
 * Starts the editor from a read made for this opening, never from the cache: a save replaces the
 * whole set, so a cached start would drop what someone saved since.
 */
function ScreeningLoader(props: Props & { onRefused: () => void }) {
  const { t } = useTranslation();
  const query = useQuery({
    ...screeningQuestionsQueryOptions(props.unitId, props.job.id),
    refetchOnMount: "always",
  });
  const [read, setRead] = useState<{ set: ScreeningQuestionSet | null }>();
  // A failed read has `isSuccess` false, whatever the cache holds.
  if (read === undefined && query.isFetchedAfterMount && query.isSuccess && !query.isFetching) {
    setRead({ set: query.data });
  }

  if (read) return <ScreeningEditor {...props} stored={read.set} />;
  return (
    <EditorSection testId="job-screening" title={t("jobs.screening.title")}>
      {query.isError && !query.isFetching ? (
        <QueryError
          error={query.error}
          testId="job-screening-load-error"
          message={t("jobs.screening.loadFailed")}
          retryLabel={t("jobs.retry")}
          onRetry={() => void query.refetch()}
        />
      ) : (
        <QueryLoading testId="job-screening-loading" label={t("jobs.screening.loading")} />
      )}
    </EditorSection>
  );
}

export function ScreeningEditor({
  unitId,
  job,
  stored,
  onUnsavedChange,
  unitSwitch,
  onRefused,
}: Props & { stored: ScreeningQuestionSet | null; onRefused: () => void }) {
  const { t, i18n } = useTranslation();
  const errorText = useErrorText();
  const queryClient = useQueryClient();
  // The set the edit started from: a background read never moves it under an open edit.
  const [baseline, setBaseline] = useState(stored);
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const form = useForm<ScreeningFormValues>({ defaultValues: screeningFormValues(stored) });
  const questions = useFieldArray({ control: form.control, name: "questions", keyName: "rowKey" });
  const { ref, moved } = useMoveFocus("screening-question");

  const show = (set: ScreeningQuestionSet | null) => {
    setBaseline(set);
    form.reset(screeningFormValues(set));
  };
  const mutation = useMutation({
    mutationFn: (values: ScreeningFormValues) =>
      write(() => saveScreeningQuestions(queryClient, unitId, job.id, screeningBody(values))),
    onSuccess: show,
    onError: async (error, values) => {
      if (isApiError(error)) applyScreeningErrors(form, i18n, error);
      if (isApiError(error) && error.status === 409) {
        // Before the job is read again: a closed job would otherwise take the editor away.
        onRefused();
        void queryClient.invalidateQueries({ queryKey: jobQueryOptions(unitId, job.id).queryKey });
      }
      if (!isWriteOutcomeUnknown(error)) return;
      // The save may be stored (ADR 0022 §4): read again, and show it when it holds what was sent.
      const read = await queryClient
        .fetchQuery({ ...screeningQuestionsQueryOptions(unitId, job.id), staleTime: 0 })
        .catch(() => undefined);
      if (read !== undefined && holdsTexts(read, screeningBody(values))) show(read);
    },
  });

  const { isDirty, errors } = form.formState;
  const { blocker: leaving, openedBy } = useLeaveGuard(isDirty);
  useReportUnsaved(isDirty, unitId, openedBy, onUnsavedChange);
  const count = questions.fields.length;
  const findings = findingsByText(baseline);

  return (
    <EditorSection testId="job-screening" title={t("jobs.screening.title")} description={t("jobs.screening.hint")}>
      <FormProvider {...form}>
        <form
          noValidate
          className="flex flex-col gap-4"
          onSubmit={form.handleSubmit((values) => {
            // Nothing changed, nothing sent. The button stays enabled, so it keeps the keyboard.
            if (isDirty && !mutation.isPending) mutation.mutate(values);
          })}
        >
          <div ref={ref} className="flex flex-col gap-4">
            {count === 0 ? (
              <EmptyList testId="job-screening-empty">{t("jobs.screening.empty")}</EmptyList>
            ) : (
              <ol className="flex flex-col gap-4">
                {questions.fields.map((row, index) => (
                  <QuestionFields
                    key={row.rowKey}
                    index={index}
                    count={count}
                    // A stored set keeps at least one question.
                    canRemove={count > 1 || baseline === null}
                    findings={findings}
                    language={job.language}
                    onMove={(to) => {
                      moved(index, to);
                      questions.move(index, to);
                    }}
                    onRemove={() => questions.remove(index)}
                  />
                ))}
              </ol>
            )}
          </div>
          <ListError testId="job-screening-list-error" error={errorText(errors.questions?.root?.message)} />
          {mutation.isError ? (
            <FormAlert testId="job-screening-error">{t(screeningFailureKey(mutation.error))}</FormAlert>
          ) : null}
          {mutation.isSuccess && !isDirty ? (
            <p role="status" data-testid="job-screening-saved" className="text-muted-foreground text-sm">
              {t("jobs.screening.saved")}
            </p>
          ) : null}
          <div className="flex flex-wrap justify-between gap-2">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={count >= MAX_QUESTIONS}
              onClick={() => questions.append(emptyQuestion())}
              data-testid="job-screening-add"
            >
              <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("jobs.screening.addQuestion")}
            </Button>
            <Button type="submit" variant="outline" size="sm" data-testid="job-screening-save">
              {t("jobs.screening.save")}
            </Button>
          </div>
        </form>
      </FormProvider>
      <LeaveDialog
        open={leaving.status === "blocked" || !!unitSwitch}
        onStay={() => {
          leaving.reset?.();
          unitSwitch?.stay();
        }}
        onLeave={() => (leaving.status === "blocked" ? leaving.proceed?.() : unitSwitch?.leave())}
        title={t("jobs.editor.leave.title")}
        description={t("jobs.editor.leave.description")}
        stayLabel={t("jobs.editor.leave.stay")}
        leaveLabel={t("jobs.editor.leave.confirm")}
        testId="job-screening-leave"
      />
    </EditorSection>
  );
}
