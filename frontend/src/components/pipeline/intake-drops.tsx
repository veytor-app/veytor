import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { MONO_CLASSES, useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError } from "@/components/shell/query-status";
import { hasUnitPermission, useMe } from "@/lib/access";
import { intakeDropsQueryOptions } from "@/lib/fast-apply";

/** Public submissions to this job that were dropped, and today's email ceiling (spec §7.6). */
export function IntakeDrops({ unit, job }: { unit: string; job: string }) {
  const me = useMe();
  if (!hasUnitPermission(me, unit, "applications.read")) return null;
  return <Drops unit={unit} job={job} />;
}

function Drops({ unit, job }: { unit: string; job: string }) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const drops = useQuery(intakeDropsQueryOptions(unit, job));
  if (drops.isError) {
    return (
      <QueryError
        error={drops.error}
        testId="intake-drops-error"
        message={t("jobs.fastApply.drops.loadFailed")}
        retryLabel={t("pipeline.retry")}
        onRetry={() => void drops.refetch()}
      />
    );
  }
  const reached = drops.data?.confirmation_email_ceiling_reached_at;
  const items = drops.data?.items.filter((item) => item.dropped_count > 0) ?? [];
  if (!reached && items.length === 0) return null;
  return (
    <div className="bg-card border-s-warning mb-3 grid gap-2 shadow-card rounded-xl border border-s-2 p-3 text-sm">
      {reached && (
        <p data-testid="intake-ceiling">
          {t("jobs.fastApply.drops.ceiling")}{" "}
          <time className={MONO_CLASSES} dateTime={reached}>
            {formatDate(reached)}
          </time>
        </p>
      )}
      {items.length > 0 && (
        <ul className="flex flex-wrap gap-x-4 gap-y-1" data-testid="intake-drops">
          {items.map((item) => (
            <li key={item.reason} data-testid={`intake-drop-${item.reason}`}>
              {t(`jobs.fastApply.drops.reasons.${item.reason}`, { count: item.dropped_count })}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
