import { useTranslation } from "react-i18next";

import { useRequestLabels } from "@/components/candidates/candidate-labels";
import type { ApiPortalMe } from "@/lib/portal";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { PortalRequestStatus } from "./portal-request-status";
import { PortalDetail, PortalSection } from "./portal-section";

export function PhoneRequests({
  requests,
  days,
}: {
  requests: ApiPortalMe["requests"];
  days: ApiPortalMe["profile"]["response_days"];
}) {
  const { t } = useTranslation();
  const labels = useRequestLabels();
  const format = useFormatDate();
  const channels = new Map([
    ["portal", t("privacy.phone.portal")],
    ["phone_call", t("privacy.phone.call")],
    ["in_person", t("privacy.phone.inPerson")],
    ["letter", t("privacy.phone.letter")],
  ]);
  return (
    <PortalSection
      id="privacy-requests"
      title={t("privacy.requests.title")}
      description={t("privacy.phone.policy", {
        exportDays: days.export,
        erasureDays: days.erasure,
        reviewDays: days.review,
      })}
    >
      <p className="text-sm" data-testid="phone-request-help">
        {t("privacy.phone.answerHelp")}
      </p>
      {requests.length === 0 && (
        <p className="text-muted-foreground text-sm" data-testid="privacy-requests-empty">
          {t("privacy.requests.empty")}
        </p>
      )}
      {requests.map(({ id, kind, status, received_via, created_at, completed_at }) => (
        <article
          key={id}
          data-testid={`privacy-request-${id}`}
          data-kind={kind}
          data-status={status}
          className="bg-card text-card-foreground grid gap-3 shadow-card rounded-xl border p-5"
        >
          <header className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="font-display font-medium">{labels.kind(kind)}</h3>
            <PortalRequestStatus status={status} testId={`privacy-request-status-${id}`} />
          </header>
          <dl className="grid gap-3 sm:grid-cols-3">
            <PortalDetail label={t("privacy.phone.channel")} testId={`privacy-request-channel-${id}`}>
              {channels.get(received_via) ?? t("privacy.phone.other")}
            </PortalDetail>
            <PortalDetail label={t("privacy.requests.columns.created")} testId={`privacy-request-created-${id}`}>
              <span className={MONO_CLASSES} {...USER_CONTENT}>
                {format(created_at)}
              </span>
            </PortalDetail>
            {completed_at && (
              <PortalDetail label={t("privacy.requests.columns.completed")} testId={`privacy-request-completed-${id}`}>
                <span className={MONO_CLASSES} {...USER_CONTENT}>
                  {format(completed_at)}
                </span>
              </PortalDetail>
            )}
          </dl>
        </article>
      ))}
    </PortalSection>
  );
}
