import { type FormEvent, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { MONO_CLASSES, useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { hasOrgPermission, useMe } from "@/lib/access";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import { confirmationEmailsQueryOptions, updateConfirmationEmails } from "@/lib/fast-apply";
import { onlineWrites, writeFailureKey } from "@/lib/not-sent";

/** The organization's daily confirmation email ceiling and today's count (spec §5.12). */
export function ConfirmationEmailsCard() {
  const me = useMe();
  if (!me || !hasOrgPermission(me, "privacy.read")) return null;
  return <Ceiling organization={me.organization.id} editable={hasOrgPermission(me, "privacy.manage")} />;
}

function Ceiling({ organization, editable }: { organization: string; editable: boolean }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const client = useQueryClient();
  const options = confirmationEmailsQueryOptions(organization);
  const usage = useQuery(options);
  const [draft, setDraft] = useState<string>();
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const save = useMutation({
    mutationFn: (ceiling: number) => write(() => updateConfirmationEmails(ceiling)),
    onSuccess: (data) => {
      client.setQueryData(options.queryKey, data);
      setDraft(undefined);
    },
  });
  const value = draft ?? String(usage.data?.daily_ceiling ?? "");

  function submit(event: FormEvent) {
    event.preventDefault();
    save.mutate(Number(value));
  }

  return (
    <section className="bg-card grid gap-3 shadow-card rounded-xl border p-5" data-testid="confirmation-emails">
      <h2 className="font-display text-xl font-bold">{t("jobs.fastApply.emails.title")}</h2>
      <p className="text-muted-foreground text-sm">{t("jobs.fastApply.emails.description")}</p>
      {usage.isPending && <QueryLoading testId="confirmation-emails-loading" label={t("jobs.fastApply.loading")} />}
      {usage.isError && (
        <QueryError
          error={usage.error}
          testId="confirmation-emails-error"
          message={t("jobs.fastApply.emails.loadFailed")}
          retryLabel={t("pipeline.retry")}
          onRetry={() => void usage.refetch()}
        />
      )}
      {usage.data && (
        <>
          <p className="text-sm" data-testid="confirmation-emails-sent">
            {t("jobs.fastApply.emails.sent")}{" "}
            <span className={MONO_CLASSES}>
              {usage.data.sent} / {usage.data.daily_ceiling}
            </span>
          </p>
          {usage.data.reached_at && (
            <p className="text-sm" data-testid="confirmation-emails-reached">
              {t("jobs.fastApply.drops.ceiling")}{" "}
              <time className={MONO_CLASSES} dateTime={usage.data.reached_at}>
                {formatDate(usage.data.reached_at)}
              </time>
            </p>
          )}
          {editable && (
            <form className="flex flex-wrap items-end gap-2" onSubmit={submit}>
              <div className="grid gap-1">
                <Label htmlFor="confirmation-emails-ceiling">{t("jobs.fastApply.emails.ceiling")}</Label>
                <Input
                  id="confirmation-emails-ceiling"
                  type="number"
                  min={100}
                  max={100000}
                  required
                  className="w-40 font-mono"
                  value={value}
                  onChange={(event) => setDraft(event.target.value)}
                  data-testid="confirmation-emails-ceiling"
                />
              </div>
              <Button type="submit" size="sm" disabled={save.isPending} data-testid="confirmation-emails-save">
                {t("jobs.fastApply.emails.save")}
              </Button>
            </form>
          )}
          {save.isError && (
            <p role="alert" className="text-destructive text-sm" data-testid="confirmation-emails-save-error">
              {t(writeFailureKey(save.error, "jobs.fastApply.emails.saveFailed" as const))}
            </p>
          )}
        </>
      )}
    </section>
  );
}
