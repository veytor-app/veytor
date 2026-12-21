import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { z } from "zod";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { hasOrgPermission, useMe } from "@/lib/access";
import { codeChannel, publicWarning, saveCeiling } from "@/lib/code-channel";

export function CodeChannelPanel() {
  const { t } = useTranslation();
  const manage = hasOrgPermission(useMe(), "privacy.manage");
  const query = useQuery(codeChannel);
  if (query.isPending) return <QueryLoading testId="channel-loading" label={t("channel.loading")} />;
  if (query.isError)
    return (
      <QueryError
        error={query.error}
        testId="channel-error"
        message={t("channel.failed")}
        retryLabel={t("settings.privacy.retry")}
        onRetry={() => void query.refetch()}
      />
    );
  const { day, lanes, today_ceiling, daily_ceiling, channel_configured } = query.data;
  const pending = query.data.deferred_privacy_notices;
  const warning = publicWarning(lanes.public);
  return (
    <section
      className="bg-card @container mt-6 grid min-w-0 grid-cols-1 gap-4 rounded-md border p-4 text-sm"
      data-testid="code-channel"
    >
      <header className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="font-display text-lg font-semibold tracking-tight">{t("channel.title")}</h2>
        <span className="font-mono tabular-nums">{t("channel.day", { day })}</span>
      </header>
      {!channel_configured && <p>{t("channel.off")}</p>}
      <dl className="grid grid-cols-2 gap-3 border-y py-3 @2xl:grid-cols-4">
        {(["public", "confirm", "notice", "recovery"] as const).map((key) => (
          <div key={key}>
            <dt className="text-muted-foreground">{t(`channel.${key}`)}</dt>
            <dd data-testid={`channel-${key}`} className="font-mono tabular-nums">
              {t("channel.usage", lanes[key])}
            </dd>
          </div>
        ))}
      </dl>
      <dl className="flex flex-wrap items-baseline justify-between gap-2">
        <dt>{t("channel.deferred")}</dt>
        <dd data-testid="channel-deferred" aria-live="polite">
          {typeof pending === "number" && Number.isSafeInteger(pending) && pending >= 0 ? (
            <span className="font-mono tabular-nums">{t("channel.pendingTotal", { total: pending })}</span>
          ) : (
            t("channel.unavailable")
          )}
        </dd>
      </dl>
      {warning && (manage || warning === "spent") && (
        <p role="status" data-testid="channel-warning" className="rounded-md border p-3">
          {t(`channel.${warning}`)}
        </p>
      )}
      <p className="font-mono tabular-nums" data-testid="channel-limits">
        {t("channel.limits", { daily: daily_ceiling, today: today_ceiling })}
      </p>
      {manage && <Ceilings key={day} daily={daily_ceiling} today={today_ceiling} />}
      <p className="text-muted-foreground">{t("channel.billing")}</p>
    </section>
  );
}

function Ceilings({ daily, today }: { daily: number; today: number }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const save = useMutation({
    mutationFn: saveCeiling,
    retry: false,
    onSuccess: async (data) => {
      await client.cancelQueries({ queryKey: codeChannel.queryKey });
      client.setQueryData(codeChannel.queryKey, data);
    },
    onError: () => client.invalidateQueries({ queryKey: codeChannel.queryKey }),
  });
  return (
    <div className="grid gap-3">
      <p>{t("channel.help")}</p>
      <div className="grid grid-cols-1 gap-4 @3xl:grid-cols-2">
        {(["daily", "today"] as const).map((mode) => {
          const raise = mode === "today";
          const current = raise ? today : daily;
          return (
            <CeilingForm
              key={`${mode}-${current}`}
              mode={mode}
              current={current}
              pending={save.isPending}
              submit={(value) => save.mutate({ today: raise, value })}
            />
          );
        })}
      </div>
      {save.isError && <p role="alert">{t("channel.saveFailed")}</p>}
      {save.isSuccess && (
        <p role="status" data-testid="channel-saved">
          {t("channel.saved")}
        </p>
      )}
    </div>
  );
}

function CeilingForm({
  mode,
  current,
  pending,
  submit,
}: {
  mode: "daily" | "today";
  current: number;
  pending: boolean;
  submit: (value: number) => void;
}) {
  const { t } = useTranslation();
  const raise = mode === "today";
  const min = raise ? current + 1 : 40;
  const { register, handleSubmit } = useForm<{ value: number }>();
  const id = `channel-${mode}`;
  if (min > 10000) return <p>{t("channel.maximum")}</p>;
  return (
    <form className="grid min-w-0 grid-cols-1 gap-2" onSubmit={handleSubmit(({ value }) => submit(value))}>
      <Label htmlFor={id}>{t(`channel.${mode}`)}</Label>
      <div className="flex flex-wrap gap-2">
        <Input
          className="w-28 font-mono tabular-nums"
          type="number"
          id={id}
          data-testid={id}
          required
          min={min}
          max={10000}
          defaultValue={raise ? undefined : current}
          {...register("value", {
            valueAsNumber: true,
            validate: (value) => z.number().int().min(min).max(10000).safeParse(value).success,
          })}
        />
        <Button
          className="h-auto min-h-9 max-w-full whitespace-normal"
          type="submit"
          data-testid={`${id}-save`}
          disabled={pending}
        >
          {t(raise ? "channel.raise" : "channel.save")}
        </Button>
      </div>
    </form>
  );
}
