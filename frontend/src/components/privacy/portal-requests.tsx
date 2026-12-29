import { useState } from "react";

import { Link } from "@tanstack/react-router";

import { MessageSquare } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useRequestLabels } from "@/components/candidates/candidate-labels";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import type { ExportGap } from "@/lib/export-completeness";
import type { PortalMe } from "@/lib/portal";

import { IncompleteExport } from "./incomplete-export";
import { PortalConfirmation } from "./portal-confirmation";
import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { PortalRequestStatus } from "./portal-request-status";
import { PortalSection } from "./portal-section";
import type { ErasureConfirmation } from "./use-erasure-confirmation";

/**
 * The candidate's privacy requests (spec §7.3 `requests`, §9 S8 AC 1): each with its kind, status,
 * dates, and deadline, and a link to its page, where an answer is read.
 */
export function PortalRequests({
  organizationSlug,
  me,
  erasure,
}: {
  organizationSlug: string;
  me: PortalMe;
  erasure: ErasureConfirmation;
}) {
  const { t } = useTranslation();
  const { requests } = me;
  const labels = useRequestLabels();
  const formatDate = useFormatDate();
  const [gaps, setGaps] = useState<Record<string, ExportGap | null>>({});

  return (
    <PortalSection
      id="privacy-requests"
      title={t("privacy.requests.title")}
      description={t("privacy.requests.description")}
    >
      <div>
        <Button variant="outline" asChild>
          <Link
            to="/privacy/$organizationSlug/requests/new"
            params={{ organizationSlug }}
            data-testid="privacy-review-new"
          >
            <MessageSquare size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("privacy.requests.new")}
          </Link>
        </Button>
      </div>
      {requests.length === 0 ? (
        <p
          className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
          data-testid="privacy-requests-empty"
        >
          {t("privacy.requests.empty")}
        </p>
      ) : (
        <div className="bg-card text-card-foreground shadow-card rounded-xl border">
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
                    <Link
                      to="/privacy/$organizationSlug/requests/$requestId"
                      params={{ organizationSlug, requestId: request.id }}
                      data-testid={`privacy-request-link-${request.id}`}
                      className="text-foreground focus-visible:ring-ring/50 rounded-sm font-medium underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
                    >
                      {labels.kind(request.kind)}
                    </Link>
                    {request.status === "awaiting_identity_check" &&
                    (request.kind === "export" || request.kind === "erasure") ? (
                      <PortalConfirmation
                        me={me}
                        organizationSlug={organizationSlug}
                        id={request.id}
                        kind={request.kind}
                        erasure={erasure}
                        onExported={(gap) => setGaps((known) => ({ ...known, [request.id]: gap }))}
                      />
                    ) : null}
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
                    {/* A file downloaded here says itself what it left out; until then the request does. */}
                    {(request.id in gaps ? gaps[request.id] : request.completeness === "partial") ? (
                      <span className="mt-1 block max-w-64 min-w-40 text-xs whitespace-normal">
                        <IncompleteExport audience="candidate" gap={gaps[request.id] ?? undefined} />
                      </span>
                    ) : null}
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
