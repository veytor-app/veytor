import { type FormEvent, type RefObject, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isApiError } from "@/lib/api-client";
import { isTranslationKey } from "@/lib/i18n";
import {
  createSchedulingLink,
  interviewersQuery,
  refreshScheduling,
  type SchedulingLink,
  schedulingErrorKey,
} from "@/lib/scheduling/api";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";

const DURATIONS = Array.from({ length: 16 }, (_, index) => (index + 1) * 15);

const NUMBERS = [
  { field: "min_notice_hours", min: 0, max: 168, initial: "12" },
  { field: "horizon_days", min: 1, max: 60, initial: "14" },
  { field: "expires_in_days", min: 1, max: 30, initial: "7" },
] as const;

const SERVER_FIELDS = [
  "interviewer_user_id",
  "title",
  "duration_minutes",
  "min_notice_minutes",
  "horizon_days",
  "expires_in_days",
] as const;

type Props = {
  unit: string;
  applicationId: string;
  close: () => void;
  created: (link: SchedulingLink) => void;
};

/** "Schedule interview" with one interviewer (spec S5 item 4). */
export function ScheduleDialog({
  open,
  returnFocus,
  ...props
}: Props & { open: boolean; returnFocus: RefObject<HTMLButtonElement | null> }) {
  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : props.close())}>
      {open ? (
        <DialogContent
          data-testid="scheduling-dialog"
          className="top-1/2 max-h-[calc(100dvh-2rem)] -translate-y-1/2 gap-4 overflow-y-auto p-6"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            returnFocus.current?.focus();
          }}
        >
          <ScheduleForm {...props} />
        </DialogContent>
      ) : null}
    </Dialog>
  );
}

function ScheduleForm({ unit, applicationId, close, created }: Props) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const members = useQuery(interviewersQuery(unit));
  const [interviewer, setInterviewer] = useState("");
  const [title, setTitle] = useState("");
  const [duration, setDuration] = useState("60");
  const [numbers, setNumbers] = useState<Record<string, string>>(
    Object.fromEntries(NUMBERS.map(({ field, initial }) => [field, initial])),
  );
  const [missing, setMissing] = useState(false);
  const create = useMutation({
    mutationFn: () =>
      createSchedulingLink(unit, applicationId, {
        interviewer_user_id: interviewer,
        title: title.trim(),
        duration_minutes: Number(duration),
        min_notice_minutes: Number(numbers.min_notice_hours) * 60,
        horizon_days: Number(numbers.horizon_days),
        expires_in_days: Number(numbers.expires_in_days),
      }),
    networkMode: "always",
    onSuccess: (link) => {
      created(link);
      close();
    },
    onSettled: () => refreshScheduling(client),
  });
  function submit(event: FormEvent) {
    event.preventDefault();
    const incomplete = !interviewer || !title.trim();
    setMissing(incomplete);
    if (!incomplete && !create.isPending) create.mutate();
  }
  const error = create.error;
  const fields = isApiError(error) ? serverFieldErrors(error, SERVER_FIELDS) : [];
  const fieldError = (field: (typeof SERVER_FIELDS)[number]) => {
    const found = isApiError(error) && fields.find((item) => item.field === field);
    if (!found) return null;
    // A title finding of the legal guardrail has a rule code that the field messages do not list.
    const known = found.code && isTranslationKey(i18n, `errors.fields.${found.code}`);
    return (
      <p className="text-destructive text-sm" data-testid={`scheduling-error-${field}`}>
        {field === "title" && !known ? t("interviews.scheduling.errors.title") : t(fieldErrorKey(i18n, found.code))}
      </p>
    );
  };
  return (
    <form onSubmit={submit} className="space-y-3" noValidate>
      <DialogTitle>{t("interviews.scheduling.form.title")}</DialogTitle>
      <DialogDescription>{t("interviews.scheduling.form.description")}</DialogDescription>
      {members.isPending ? (
        <QueryLoading testId="scheduling-members-loading" label={t("interviews.scheduling.loading")} />
      ) : null}
      {members.isError ? (
        <QueryError
          error={members.error}
          testId="scheduling-members-error"
          message={t("interviews.scheduling.errors.load")}
          retryLabel={t("interviews.scheduling.retry")}
          onRetry={() => void members.refetch()}
        />
      ) : null}
      <div className="space-y-1">
        <Label htmlFor="scheduling-interviewer">{t("interviews.scheduling.form.interviewer")}</Label>
        <Select value={interviewer} onValueChange={setInterviewer}>
          <SelectTrigger id="scheduling-interviewer" className="w-full" data-testid="scheduling-interviewer">
            <SelectValue placeholder={t("interviews.scheduling.form.choose")} />
          </SelectTrigger>
          <SelectContent>
            {members.data?.map((member) => (
              <SelectItem
                key={member.user_id}
                value={member.user_id}
                data-testid={`scheduling-interviewer-${member.user_id}`}
              >
                <bdi {...USER_CONTENT}>{member.display_name ?? member.email}</bdi>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        {fieldError("interviewer_user_id")}
      </div>
      <div className="space-y-1">
        <Label htmlFor="scheduling-title">{t("interviews.scheduling.form.interviewTitle")}</Label>
        <Input
          id="scheduling-title"
          value={title}
          maxLength={120}
          data-testid="scheduling-title"
          aria-describedby="scheduling-title-hint"
          onChange={(event) => setTitle(event.target.value)}
        />
        <p id="scheduling-title-hint" className="text-muted-foreground text-xs">
          {t("interviews.scheduling.form.titleHint")}
        </p>
        {fieldError("title")}
      </div>
      <div className="grid gap-3 sm:grid-cols-2">
        <div className="space-y-1">
          <Label htmlFor="scheduling-duration">{t("interviews.scheduling.form.duration")}</Label>
          <Select value={duration} onValueChange={setDuration}>
            <SelectTrigger id="scheduling-duration" className="w-full" data-testid="scheduling-duration">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {DURATIONS.map((minutes) => (
                <SelectItem key={minutes} value={String(minutes)}>
                  {t("interviews.scheduling.minutes", { count: minutes })}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          {fieldError("duration_minutes")}
        </div>
        {NUMBERS.map(({ field, min, max }) => (
          <div key={field} className="space-y-1">
            <Label htmlFor={`scheduling-${field}`}>{t(`interviews.scheduling.form.${field}`)}</Label>
            <Input
              id={`scheduling-${field}`}
              type="number"
              inputMode="numeric"
              min={min}
              max={max}
              step={1}
              required
              value={numbers[field]}
              data-testid={`scheduling-${field}`}
              onChange={(event) => setNumbers((current) => ({ ...current, [field]: event.target.value }))}
              className="tabular-nums"
            />
            {fieldError(field === "min_notice_hours" ? "min_notice_minutes" : field)}
          </div>
        ))}
      </div>
      {missing && (!interviewer || !title.trim()) ? (
        <p role="alert" className="text-destructive text-sm" data-testid="scheduling-missing">
          {t("interviews.scheduling.form.missing")}
        </p>
      ) : null}
      {error ? (
        <div role="alert" className="text-destructive space-y-1 text-sm" data-testid="scheduling-create-error">
          <p>{t(schedulingErrorKey(error))}</p>
          {isApiError(error) && error.interviewers ? (
            <ul data-testid="scheduling-ineligible">
              {error.interviewers.map(({ user, eligibility }) => {
                const key = `interviews.scheduling.eligibility.${eligibility}`;
                return (
                  <li key={user.id}>
                    <bdi {...USER_CONTENT}>{user.display_name}</bdi>
                    {": "}
                    {isTranslationKey(i18n, key) ? t(key) : t("interviews.scheduling.eligibility.other")}
                  </li>
                );
              })}
            </ul>
          ) : null}
        </div>
      ) : null}
      <div className="flex justify-end gap-2">
        <Button type="button" variant="outline" onClick={close}>
          {t("interviews.scheduling.back")}
        </Button>
        <Button type="submit" disabled={create.isPending} data-testid="scheduling-submit">
          {t("interviews.scheduling.form.submit")}
        </Button>
      </div>
    </form>
  );
}
