import { type FormEvent, type RefObject, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { isApiError } from "@/lib/api-client";
import { isTranslationKey } from "@/lib/i18n";
import {
  createSchedulingLink,
  interviewersQuery,
  refreshScheduling,
  type SchedulingLink,
  schedulingErrorKey,
} from "@/lib/scheduling/api";
import { poolsQuery } from "@/lib/scheduling/pools";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";

const DURATIONS = Array.from({ length: 16 }, (_, index) => (index + 1) * 15);

const NUMBERS = [
  { field: "min_notice_hours", min: 0, max: 168, initial: "12" },
  { field: "horizon_days", min: 1, max: 60, initial: "14" },
  { field: "expires_in_days", min: 1, max: 30, initial: "7" },
] as const;

const SERVER_FIELDS = [
  "interviewer_user_id",
  "pool_id",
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

/** "Schedule interview" with one interviewer or an interviewer pool (spec S5 item 4). */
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
  const pools = useQuery(poolsQuery(unit, false));
  // `user:<id>` or `pool:<id>`: the link names one or the other.
  const [choice, setChoice] = useState("");
  const pool = pools.data?.find(({ id }) => choice === `pool:${id}`);
  // A pool archived meanwhile leaves the list, so it is no longer chosen.
  const chosen = choice.startsWith("pool:") && !pool ? "" : choice;
  const [title, setTitle] = useState("");
  const [duration, setDuration] = useState("60");
  const [numbers, setNumbers] = useState<Record<string, string>>(
    Object.fromEntries(NUMBERS.map(({ field, initial }) => [field, initial])),
  );
  const [submitted, setSubmitted] = useState(false);
  const create = useMutation({
    mutationFn: () =>
      createSchedulingLink(unit, applicationId, {
        ...(pool ? { pool_id: pool.id } : { interviewer_user_id: chosen.slice("user:".length) }),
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
    setSubmitted(true);
    // An emptied number would be sent as 0, which the server accepts for the minimum notice.
    const blank = NUMBERS.find(({ field }) => numbers[field]?.trim() === "");
    if (blank)
      (event.currentTarget as HTMLFormElement).querySelector<HTMLInputElement>(`[name="${blank.field}"]`)?.focus();
    if (chosen && title.trim() && !blank && !create.isPending) create.mutate();
  }
  const error = create.error;
  const fields = isApiError(error) ? serverFieldErrors(error, SERVER_FIELDS) : [];
  const fieldError = (field: (typeof SERVER_FIELDS)[number]) => {
    const found = isApiError(error) && fields.find((item) => item.field === field);
    if (!found) return undefined;
    // A title finding of the legal guardrail has a rule code that the field messages do not list.
    const known = found.code && isTranslationKey(i18n, `errors.fields.${found.code}`);
    return field === "title" && !known ? t("interviews.scheduling.errors.title") : t(fieldErrorKey(i18n, found.code));
  };
  return (
    <form onSubmit={submit} className="space-y-3" noValidate>
      <DialogTitle>{t("interviews.scheduling.form.title")}</DialogTitle>
      <DialogDescription>{t("interviews.scheduling.form.description")}</DialogDescription>
      {members.isPending || pools.isPending ? (
        <QueryLoading testId="scheduling-members-loading" label={t("interviews.scheduling.loading")} />
      ) : null}
      {members.isError || pools.isError ? (
        <QueryError
          error={members.error ?? pools.error}
          testId="scheduling-members-error"
          message={t("interviews.scheduling.errors.load")}
          retryLabel={t("interviews.scheduling.retry")}
          onRetry={() => {
            if (members.isError) void members.refetch();
            if (pools.isError) void pools.refetch();
          }}
        />
      ) : null}
      <FieldShell
        testId="scheduling-interviewer"
        label={t("interviews.scheduling.form.interviewer")}
        hint={
          pool
            ? t("interviews.scheduling.form.poolHint", {
                allocation: t(`settings.interviewerPools.allocations.${pool.allocation}.label`),
                eligible: pool.members.filter(({ eligibility }) => eligibility === "eligible").length,
                count: pool.members.length,
              })
            : undefined
        }
        error={fieldError("interviewer_user_id") ?? fieldError("pool_id")}
      >
        {(control) => (
          <Select value={chosen} onValueChange={setChoice}>
            <SelectTrigger {...control} className="w-full" data-testid="scheduling-interviewer">
              <SelectValue placeholder={t("interviews.scheduling.form.choose")} />
            </SelectTrigger>
            <SelectContent>
              {pools.data?.length ? (
                <SelectGroup>
                  <SelectLabel>{t("interviews.scheduling.form.pools")}</SelectLabel>
                  {pools.data.map(({ id, name }) => (
                    <SelectItem key={id} value={`pool:${id}`} data-testid={`scheduling-pool-${id}`}>
                      <bdi {...USER_CONTENT}>{name}</bdi>
                    </SelectItem>
                  ))}
                </SelectGroup>
              ) : null}
              <SelectGroup>
                <SelectLabel>{t("interviews.scheduling.form.people")}</SelectLabel>
                {members.data?.map((member) => (
                  <SelectItem
                    key={member.user_id}
                    value={`user:${member.user_id}`}
                    data-testid={`scheduling-interviewer-${member.user_id}`}
                  >
                    <bdi {...USER_CONTENT}>{member.display_name ?? member.email}</bdi>
                  </SelectItem>
                ))}
              </SelectGroup>
            </SelectContent>
          </Select>
        )}
      </FieldShell>
      <FieldShell
        testId="scheduling-title"
        label={t("interviews.scheduling.form.interviewTitle")}
        hint={t("interviews.scheduling.form.titleHint")}
        error={fieldError("title")}
      >
        {(control) => (
          <Input
            {...control}
            value={title}
            maxLength={120}
            data-testid="scheduling-title"
            onChange={(event) => setTitle(event.target.value)}
          />
        )}
      </FieldShell>
      <div className="grid gap-3 sm:grid-cols-2">
        <FieldShell
          testId="scheduling-duration"
          label={t("interviews.scheduling.form.duration")}
          error={fieldError("duration_minutes")}
        >
          {(control) => (
            <Select value={duration} onValueChange={setDuration}>
              <SelectTrigger {...control} className="w-full" data-testid="scheduling-duration">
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
          )}
        </FieldShell>
        {NUMBERS.map(({ field, min, max }) => (
          <FieldShell
            key={field}
            testId={`scheduling-${field}`}
            label={t(`interviews.scheduling.form.${field}`)}
            error={
              submitted && numbers[field]?.trim() === ""
                ? t("interviews.scheduling.form.numberRequired")
                : fieldError(field === "min_notice_hours" ? "min_notice_minutes" : field)
            }
          >
            {(control) => (
              <Input
                {...control}
                name={field}
                type="number"
                inputMode="numeric"
                min={min}
                max={max}
                step={1}
                required
                value={numbers[field]}
                data-testid={`scheduling-${field}`}
                onChange={(event) => {
                  const value = event.currentTarget.value;
                  setNumbers((current) => ({ ...current, [field]: value }));
                }}
                className="tabular-nums"
              />
            )}
          </FieldShell>
        ))}
      </div>
      {submitted && (!chosen || !title.trim()) ? (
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
