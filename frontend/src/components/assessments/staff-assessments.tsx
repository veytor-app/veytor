import { useEffect, useRef, useState } from "react";

import { ClipboardList } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { EmptyState } from "@/components/shell/empty-state";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { isTranslationKey } from "@/lib/i18n";

import type { Detail, StaffAssessmentsProps, Submission } from "./contract";
import { useSubmissions } from "./delivery";
import { type Action, AssessmentDialog } from "./dialog";
import { AssessmentQuestions, AssessmentResults } from "./results";

export type { StaffAssessmentsProps } from "./contract";

const times = ["invited_at", "expires_at", "started_at", "deadline_at", "finalized_at"] as const;

function Answers({ id, readDetail }: Pick<StaffAssessmentsProps, "readDetail"> & { id: string }) {
  const { t } = useTranslation();
  const [detail, setDetail] = useState<Detail>();
  const [error, setError] = useState<unknown>();

  useEffect(() => {
    if (error) return;
    const controller = new AbortController();
    void readDetail(id, controller.signal).then(
      (result) => {
        if (!controller.signal.aborted) setDetail(result);
      },
      (failure) => {
        if (!controller.signal.aborted) setError(failure);
      },
    );
    return () => controller.abort();
  }, [id, readDetail, error]);
  if (detail) return <AssessmentQuestions detail={detail} />;
  if (error)
    return (
      <QueryError
        error={error}
        testId="assessment-detail-error"
        message={t("assessments.staff.loadError")}
        retryLabel={t("assessments.staff.retry")}
        onRetry={() => {
          setError(undefined);
        }}
      />
    );
  return <QueryLoading label={t("assessments.staff.loading")} testId="assessment-detail-loading" />;
}

function Row({
  item,
  fresh,
  readDetail,
  open,
}: {
  item: Submission;
  fresh: boolean;
  readDetail: StaffAssessmentsProps["readDetail"];
  open?: (action: Action) => void;
}) {
  const { t, i18n } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  const delivery = `assessments.staff.delivery.${item.invitation_email}`;
  const status = `assessments.staff.status.${item.status}`;
  const active = item.status === "invited" || item.status === "started";
  const final = item.status === "submitted" || item.status === "timed_out";
  const withheld = item.results_erased || item.results_voided;
  const date = new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium", timeStyle: "short" });

  return (
    <article
      id={`assessment-${item.id}`}
      tabIndex={-1}
      data-testid={`assessment-${item.id}`}
      className="bg-card shadow-card grid min-w-0 gap-3 rounded-xl border p-4"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-semibold wrap-anywhere">
          <bdi {...USER_CONTENT}>{item.template.title}</bdi>
        </h3>
        {isTranslationKey(i18n, status) && <Badge variant="secondary">{t(status)}</Badge>}
      </div>
      <p className="text-muted-foreground" data-testid={`delivery-${item.id}`}>
        {fresh && isTranslationKey(i18n, delivery) ? t(delivery) : t("assessments.staff.unavailable")}
      </p>
      <dl className="grid gap-1 tabular-nums">
        {times.map(
          (key) =>
            item[key] && (
              <div key={key} className="flex flex-wrap justify-between gap-x-3">
                <dt className="text-muted-foreground">{t(`assessments.staff.times.${key}`)}</dt>
                <dd>{date.format(new Date(item[key]))}</dd>
              </div>
            ),
        )}
      </dl>
      <AssessmentResults item={item} />
      {!withheld && (active || final) && (
        <div className="flex flex-wrap gap-2">
          {open &&
            (active ? (["resend", "share", "cancel"] as const) : (["void"] as const)).map((kind) => (
              <Button
                key={kind}
                size="xs"
                variant="outline"
                data-testid={`${kind}-${item.id}`}
                onClick={() => open({ kind, item })}
              >
                {t(`assessments.staff.${kind}`)}
              </Button>
            ))}
          {final && (
            <Button
              size="xs"
              variant="outline"
              aria-expanded={expanded}
              data-testid={`detail-${item.id}`}
              onClick={() => setExpanded(!expanded)}
            >
              {t(expanded ? "assessments.staff.hide" : "assessments.staff.details")}
            </Button>
          )}
        </div>
      )}
      {final && !withheld && expanded && <Answers id={item.id} readDetail={readDetail} />}
    </article>
  );
}

export function StaffAssessments({ read, readDetail, manage, history }: StaffAssessmentsProps) {
  const { t } = useTranslation();
  const { items, error, fresh, reload } = useSubmissions(read);
  const [action, setAction] = useState<Action>();
  const [destination, setDestination] = useState<string>();
  const section = useRef<HTMLElement>(null);

  useEffect(() => {
    if (!destination || action || !items?.some((item) => item.id === destination)) return;
    const row = document.getElementById(`assessment-${destination}`);
    if (row && section.current?.contains(row)) {
      row.focus();
      setDestination(undefined);
    }
  }, [action, destination, items]);
  return (
    <>
      <section ref={section} className="grid min-w-0 gap-3" aria-label={t("assessments.staff.title")}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="font-display font-semibold">{t("assessments.staff.title")}</h2>
          {manage && (
            <Button
              size="sm"
              data-testid="assessment-send"
              disabled={Boolean(manage.sendStatus)}
              onClick={() => setAction({ kind: "send" })}
            >
              {t("assessments.staff.send")}
            </Button>
          )}
        </div>
        {manage?.sendStatus}
        {error ? (
          <QueryError
            error={error}
            testId="assessments-error"
            message={t("assessments.staff.loadError")}
            retryLabel={t("assessments.staff.retry")}
            onRetry={reload}
          />
        ) : !items ? (
          <QueryLoading label={t("assessments.staff.loading")} testId="assessments-loading" />
        ) : items.length === 0 ? (
          <EmptyState
            icon={ClipboardList}
            title={t("assessments.staff.empty")}
            description={t("assessments.staff.emptyHint")}
          />
        ) : (
          items.map((item) => (
            <Row
              key={item.id}
              item={item}
              fresh={fresh}
              readDetail={readDetail}
              open={manage ? setAction : undefined}
            />
          ))
        )}
        {action && manage && (
          <AssessmentDialog
            action={action}
            manage={manage}
            close={() => setAction((current) => (current === action ? undefined : current))}
            focusExisting={setDestination}
            reload={reload}
          />
        )}
      </section>
      {history?.(error ? [] : (items ?? []), setDestination)}
    </>
  );
}
