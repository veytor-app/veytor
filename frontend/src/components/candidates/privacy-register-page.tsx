import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Inbox } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isResolvable, type PrivacyRequest, privacyRegisterQueryOptions } from "@/lib/candidates";

import { useRequestLabels } from "./candidate-labels";
import { CodeChannelPanel } from "./code-channel-panel";
import { PrivacyRequestStatus } from "./privacy-request-status";
import { ReviewResolutionDialog } from "./review-resolution-dialog";

/**
 * `/settings/privacy` (spec §9 S9 AC 2, §7.10): the organization's privacy request register for
 * users with `privacy.read`, overdue requests first, as the API orders them, with each request's
 * deadline (the date received is on the candidate's page). "Resolve" opens the
 * review resolution form only on an open review or dispute of a unit where the user has
 * `candidates.manage`. A candidate links to their page when their unit is the active one, because
 * the candidate pages show the active unit.
 */
export function PrivacyRegisterPage() {
  const { t } = useTranslation();
  const register = useQuery(privacyRegisterQueryOptions());
  const [resolving, setResolving] = useState<PrivacyRequest | null>(null);

  return (
    <div data-testid="page-settings-privacy" className="flex flex-col">
      <PageHeader title={t("nav.settingsPrivacy")} description={t("settings.privacy.description")} />
      {register.isPending ? (
        <QueryLoading testId="privacy-register-loading" label={t("settings.privacy.loading")} />
      ) : null}
      {register.isError ? (
        <QueryError
          error={register.error}
          testId="privacy-register-error"
          message={t("settings.privacy.loadFailed")}
          retryLabel={t("settings.privacy.retry")}
          onRetry={() => void register.refetch()}
        />
      ) : null}
      {register.data && register.data.items.length === 0 ? (
        <EmptyState
          icon={Inbox}
          title={t("settings.privacy.empty.title")}
          description={t("settings.privacy.empty.description")}
        />
      ) : null}
      {register.data && register.data.items.length > 0 ? (
        <RegisterTable requests={register.data.items} onResolve={setResolving} />
      ) : null}
      <CodeChannelPanel />
      <ReviewResolutionDialog
        request={resolving}
        onOpenChange={(open) => {
          if (!open) {
            setResolving(null);
          }
        }}
      />
    </div>
  );
}

function RegisterTable({
  requests,
  onResolve,
}: {
  requests: PrivacyRequest[];
  onResolve: (request: PrivacyRequest) => void;
}) {
  const { t } = useTranslation();
  const me = useMe();
  const { unit: activeUnit } = useActiveBusinessUnit();
  const labels = useRequestLabels();
  const formatDate = useFormatDate();
  const unitName = (id: string) => me?.business_units.find((unit) => unit.id === id)?.name ?? null;

  return (
    <div className="bg-card overflow-x-auto shadow-card rounded-xl border">
      <Table data-testid="privacy-register-table">
        <TableHeader>
          <TableRow>
            <TableHead scope="col">{t("settings.privacy.columns.request")}</TableHead>
            <TableHead scope="col">{t("settings.privacy.columns.status")}</TableHead>
            <TableHead scope="col">{t("settings.privacy.columns.unit")}</TableHead>
            <TableHead scope="col">{t("settings.privacy.columns.due")}</TableHead>
            <TableHead scope="col">
              <span className="sr-only">{t("settings.privacy.columns.actions")}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {requests.map((request) => {
            const name = unitName(request.business_unit_id);
            const canResolve =
              isResolvable(request) && hasUnitPermission(me, request.business_unit_id, "candidates.manage");
            return (
              <TableRow
                key={request.id}
                data-testid={`privacy-register-row-${request.id}`}
                data-kind={request.kind}
                data-status={request.status}
                data-overdue={request.overdue}
              >
                <TableCell className="align-top">
                  <div className="flex flex-col gap-1">
                    <span className="text-sm font-medium" data-testid="privacy-register-kind">
                      {labels.kind(request.kind)}
                    </span>
                    <RequestOrigin request={request} />
                    {activeUnit?.id === request.business_unit_id ? (
                      <Link
                        to="/candidates/$candidateId"
                        params={{ candidateId: request.candidate_id }}
                        className="text-foreground text-sm font-medium underline-offset-4 hover:underline"
                        data-testid="privacy-register-candidate-link"
                      >
                        {t("settings.privacy.openCandidate")}
                      </Link>
                    ) : (
                      <span
                        className={`${MONO_CLASSES} text-muted-foreground`}
                        data-testid="privacy-register-candidate-id"
                        {...USER_CONTENT}
                      >
                        {request.candidate_id.slice(0, 8)}
                      </span>
                    )}
                  </div>
                </TableCell>
                <TableCell className="min-w-40 align-top whitespace-normal">
                  <PrivacyRequestStatus request={request} testIdPrefix="privacy-register" />
                </TableCell>
                <TableCell className="max-w-36 truncate align-top text-sm" data-testid="privacy-register-unit">
                  {name ? (
                    <span {...USER_CONTENT}>{name}</span>
                  ) : (
                    <span className="text-muted-foreground">{t("settings.privacy.unknownUnit")}</span>
                  )}
                </TableCell>
                <TableCell className={`${MONO_CLASSES} align-top`} data-testid="privacy-register-due" {...USER_CONTENT}>
                  {formatDate(request.due_at)}
                </TableCell>
                <TableCell className="text-right align-top">
                  {canResolve ? (
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => onResolve(request)}
                      data-testid="privacy-register-resolve"
                    >
                      {t("candidates.requests.resolve")}
                    </Button>
                  ) : null}
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </div>
  );
}

export function RequestOrigin({ request }: { request: Pick<PrivacyRequest, "requested_by" | "received_via"> }) {
  const { t } = useTranslation();
  if (request.requested_by !== "staff") return null;
  const via = request.received_via;
  const known = via === "phone_call" || via === "in_person" || via === "letter" || via === "other";
  return (
    <span className="text-muted-foreground text-xs whitespace-normal" data-testid="privacy-register-origin">
      {t("privacy.staffRecord.byStaff")}
      {known ? <> · {t(`candidates.notice.methods.${via}`)}</> : null}
    </span>
  );
}
