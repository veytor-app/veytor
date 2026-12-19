import { useTranslation } from "react-i18next";

import { useRequestLabels } from "@/components/candidates/candidate-labels";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import type { PortalPrivacyRequest } from "@/lib/portal";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { PortalRequestStatus } from "./portal-request-status";
import { PortalSection } from "./portal-section";

/**
 * The candidate's privacy requests (spec §7.3 `requests`, §9 S8 AC 1): each with its kind, status,
 * dates, and deadline.
 */
export function PortalRequests({ requests }: { requests: PortalPrivacyRequest[] }) {
  const { t } = useTranslation();
  const labels = useRequestLabels();
  const formatDate = useFormatDate();

  return (
    <PortalSection
      id="privacy-requests"
      title={t("privacy.requests.title")}
      description={t("privacy.requests.description")}
    >
      {requests.length === 0 ? (
        <p className="bg-card text-muted-foreground rounded-md border p-5 text-sm" data-testid="privacy-requests-empty">
          {t("privacy.requests.empty")}
        </p>
      ) : (
        <div className="bg-card text-card-foreground rounded-md border">
          <Table data-testid="privacy-requests-table">
            <TableHeader>
              <TableRow>
                <TableHead>{t("privacy.requests.columns.kind")}</TableHead>
                <TableHead>{t("privacy.requests.columns.status")}</TableHead>
                <TableHead>{t("privacy.requests.columns.created")}</TableHead>
                <TableHead>{t("privacy.requests.columns.due")}</TableHead>
                <TableHead>{t("privacy.requests.columns.completed")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {requests.map((request) => (
                <TableRow
                  key={request.id}
                  data-testid={`privacy-request-${request.id}`}
                  data-kind={request.kind}
                  data-status={request.status}
                >
                  <TableCell>
                    <span className="font-medium">{labels.kind(request.kind)}</span>
                    {request.has_response ? (
                      <span
                        className="text-muted-foreground ml-2 text-xs"
                        data-testid={`privacy-request-answered-${request.id}`}
                      >
                        {t("privacy.requests.answered")}
                      </span>
                    ) : null}
                  </TableCell>
                  <TableCell>
                    <PortalRequestStatus status={request.status} testId={`privacy-request-status-${request.id}`} />
                  </TableCell>
                  <TableCell>
                    <span className={MONO_CLASSES} {...USER_CONTENT}>
                      {formatDate(request.created_at)}
                    </span>
                  </TableCell>
                  <TableCell>
                    <span className={MONO_CLASSES} data-testid={`privacy-request-due-${request.id}`} {...USER_CONTENT}>
                      {formatDate(request.due_at)}
                    </span>
                  </TableCell>
                  <TableCell>
                    {request.completed_at ? (
                      <span className={MONO_CLASSES} {...USER_CONTENT}>
                        {formatDate(request.completed_at)}
                      </span>
                    ) : (
                      <span className="text-muted-foreground">{t("privacy.requests.notCompleted")}</span>
                    )}
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </div>
      )}
    </PortalSection>
  );
}
