import { type ReactNode, useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { hasUnitPermission } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import { JOB_STATE_CONFLICT_TYPE, type Job } from "@/lib/jobs/api";
import {
  type Approval,
  approvalsQueryOptions,
  JOB_NOT_READY_TYPE,
  type JobTransition,
  SELF_APPROVAL_TYPE,
} from "@/lib/jobs/workflow";
import { fieldErrorKey } from "@/lib/server-errors";
import type { Me } from "@/lib/session";

import { EditorSection } from "./form-controls";
import { complianceFindingLabel, JobCompliance, jobFieldSource, revealJobField } from "./job-compliance";
import { useJobLabels } from "./job-labels";
import { USER_CONTENT } from "./user-content";

export type WorkflowActions = {
  busy: boolean;
  error: unknown;
  run: (action: JobTransition, options?: { onError: (error: unknown) => void }) => void;
};

type JobWorkflowProps = {
  job: Job;
  me: Me | undefined;
  businessUnitId: string;
  editable: boolean;
  draftLocked?: boolean;
  actions: WorkflowActions;
};

export function JobWorkflow({ job, me, businessUnitId, editable, draftLocked, actions }: JobWorkflowProps) {
  const { t } = useTranslation();
  const approvals = useQuery(approvalsQueryOptions(businessUnitId, job.id));
  const canManage = hasUnitPermission(me, businessUnitId, "jobs.manage");
  const pending = job.pending_approval;
  const submittedByMe = pending?.submitted_by.kind === "user" && pending.submitted_by.id === me?.user?.id;
  const canDecide =
    !!me?.user &&
    hasUnitPermission(me, businessUnitId, "jobs.approve") &&
    (!submittedByMe || me.user.org_role === "owner");
  const snapshot = approvals.data?.items.find(({ id }) => id === pending?.id);
  const hasActions = editable || job.status === "pending_approval" || job.status === "open";
  const locked = actions.busy || draftLocked;
  const workflowError = rejectionCommentError(actions.error) ? null : actions.error;

  return (
    <div className="flex flex-col gap-4">
      <JobCompliance job={job} editable={editable} />
      {hasActions || workflowError ? (
        <EditorSection testId="job-workflow" title={t("jobs.workflow.title")}>
          {pending && snapshot ? <ApprovalSnapshot approval={snapshot} /> : null}
          <WorkflowError error={workflowError} job={job} editable={editable} />
          <div className="flex flex-wrap items-center gap-2">
            {editable ? (
              <>
                <Button
                  type="button"
                  data-testid="job-submit"
                  className="disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100"
                  onClick={() => actions.run({ action: "submit" })}
                  disabled={locked || job.compliance.blocking}
                >
                  {t("jobs.workflow.actions.submit")}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  data-testid="job-close"
                  className="disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100"
                  onClick={() => actions.run({ action: "close" })}
                  disabled={locked}
                >
                  {t("jobs.workflow.actions.close")}
                </Button>
                {draftLocked && !actions.busy ? (
                  <p className="text-muted-foreground text-sm">{t("jobs.workflow.saveFirst")}</p>
                ) : null}
              </>
            ) : null}
            {pending && canManage && submittedByMe ? (
              <Button
                type="button"
                variant="outline"
                data-testid="job-withdraw"
                disabled={locked || !pending.id}
                onClick={() => actions.run({ action: "withdraw", approvalId: pending.id })}
              >
                {t("jobs.workflow.actions.withdraw")}
              </Button>
            ) : null}
            {pending && canDecide ? (
              <>
                <Button
                  type="button"
                  data-testid="job-approve"
                  className="disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100"
                  disabled={locked || !snapshot}
                  onClick={() => actions.run({ action: "approve", approvalId: pending.id })}
                >
                  {t("jobs.workflow.actions.approve")}
                </Button>
                <RejectAction
                  key={pending.id}
                  approvalId={pending.id}
                  disabled={locked || !snapshot}
                  actions={actions}
                />
              </>
            ) : null}
            {job.status === "open" && me ? (
              <Button asChild variant="outline">
                <Link
                  to="/careers/$organizationSlug/jobs/$jobId"
                  params={{ organizationSlug: me.organization.slug, jobId: job.id }}
                  data-testid="job-public-link"
                >
                  {t("jobs.workflow.publicLink")}
                </Link>
              </Button>
            ) : null}
            {job.status === "open" && canManage ? (
              <>
                <Button
                  type="button"
                  variant="outline"
                  data-testid="job-unpublish"
                  disabled={locked}
                  onClick={() => actions.run({ action: "unpublish" })}
                >
                  {t("jobs.workflow.actions.unpublish")}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  data-testid="job-close"
                  className="disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100"
                  disabled={locked}
                  onClick={() => actions.run({ action: "close" })}
                >
                  {t("jobs.workflow.actions.close")}
                </Button>
              </>
            ) : null}
          </div>
        </EditorSection>
      ) : null}
      <EditorSection testId="job-approval-history" title={t("jobs.workflow.history")}>
        {approvals.isPending ? (
          <QueryLoading testId="job-approvals-loading" label={t("jobs.workflow.loadingHistory")} />
        ) : approvals.isError ? (
          <QueryError
            error={approvals.error}
            testId="job-approvals-error"
            message={t("jobs.workflow.historyFailed")}
            retryLabel={t("jobs.retry")}
            onRetry={() => void approvals.refetch()}
          />
        ) : (
          <ApprovalHistory items={approvals.data.items} />
        )}
      </EditorSection>
    </div>
  );
}

function ApprovalSnapshot({ approval }: { approval: Approval }) {
  const { t, i18n } = useTranslation();
  const labels = useJobLabels();

  return (
    <dl className="grid gap-3 sm:grid-cols-2">
      <div>
        <dt className="text-muted-foreground text-sm">{t("jobs.workflow.submittedHeadcount")}</dt>
        <dd className="font-mono tabular-nums" data-testid="job-approval-headcount" {...USER_CONTENT}>
          {new Intl.NumberFormat(i18n.language).format(approval.headcount)}
        </dd>
      </div>
      <div>
        <dt className="text-muted-foreground text-sm">{t("jobs.workflow.submittedPay")}</dt>
        <dd data-testid="job-approval-pay">{labels.salary(approval.salary) ?? t("jobs.details.notSet")}</dd>
      </div>
    </dl>
  );
}

/** Renders app copy around a name, so that only the name is marked as user content. */
function withName(copy: (slot: string) => string, name: ReactNode): ReactNode {
  const slot = "\u0000";
  const [before, after] = copy(slot).split(slot);
  return (
    <>
      {before}
      {name}
      {after}
    </>
  );
}

function ApprovalHistory({ items }: { items: Approval[] }) {
  const { t, i18n } = useTranslation();
  const dateFormat = new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium", timeStyle: "short" });
  if (items.length === 0) {
    return <p className="text-muted-foreground text-sm">{t("jobs.workflow.emptyHistory")}</p>;
  }
  // A principal with no name is described, never shown by its ID.
  const principalName = (principal: Approval["submitted_by"], name: string | null) => {
    const isKey = principal.kind === "api_key";
    if (name === null) {
      return t(isKey ? "jobs.workflow.unknownApiKey" : "jobs.workflow.unknownUser");
    }
    const userName = <bdi {...USER_CONTENT}>{name}</bdi>;
    return isKey ? withName((slot) => t("jobs.workflow.apiKeyName", { name: slot }), userName) : userName;
  };
  return (
    <ol className="divide-y">
      {items.map((item, index) => {
        const date = item.decided_at ?? item.submitted_at;
        const { decision } = item;
        return (
          <li key={item.id} className="space-y-1 py-2 text-sm" data-testid={`job-approval-history-${index}`}>
            <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
              <span className="font-medium">{t(`jobs.workflow.decisions.${item.decision ?? "pending"}`)}</span>
              {item.self_approved ? (
                <span className="text-muted-foreground">{t("jobs.workflow.selfApproved")}</span>
              ) : null}
              <time dateTime={date} className="text-muted-foreground font-mono text-xs tabular-nums" {...USER_CONTENT}>
                {dateFormat.format(new Date(date))}
              </time>
            </div>
            <p className="text-muted-foreground break-words">
              {withName(
                (slot) => t("jobs.workflow.submittedBy", { name: slot }),
                principalName(item.submitted_by, item.submitted_by_name),
              )}
            </p>
            {decision && item.decided_by ? (
              <p className="text-muted-foreground break-words">
                {withName(
                  (slot) => t(`jobs.workflow.decidedBy.${decision}`, { name: slot }),
                  principalName(item.decided_by, item.decided_by_name),
                )}
              </p>
            ) : null}
            {item.comment ? (
              <p className="break-words whitespace-pre-wrap" {...USER_CONTENT}>
                {item.comment}
              </p>
            ) : null}
          </li>
        );
      })}
    </ol>
  );
}

function WorkflowError({ error, job, editable }: { error: unknown; job: Job; editable: boolean }) {
  const { t, i18n } = useTranslation();
  if (!error) {
    return null;
  }
  const type = isApiError(error) ? error.type : "";
  if (isApiError(error) && type === JOB_NOT_READY_TYPE) {
    const issues = new Map((error.errors ?? []).map((issue) => [JSON.stringify([issue.pointer, issue.code]), issue]));
    return (
      <div role="alert" className="rounded-md border p-3 text-sm" data-testid="job-not-ready">
        <p className="font-semibold">{t("jobs.workflow.notReady")}</p>
        <ul className="list-disc space-y-1 ps-5">
          {Array.from(issues, ([key, { code, pointer }]) => {
            const finding = job.compliance.findings.find(
              (candidate) => candidate.code === code && candidate.pointer === pointer,
            );
            const target = jobFieldSource(job, pointer, editable);
            const message = finding
              ? complianceFindingLabel(t, finding)
              : code?.startsWith("compliance.")
                ? t("jobs.workflow.checkCompliance")
                : t(fieldErrorKey(i18n, code));
            return (
              <li key={key}>
                {message}
                {target ? (
                  <Button
                    type="button"
                    variant="link"
                    size="sm"
                    className="ms-2 h-auto max-w-full p-0 text-start break-words whitespace-normal"
                    onClick={(event) => revealJobField(event.currentTarget, target.id, finding, target.savedText)}
                  >
                    {t(target.label, { number: target.number })}
                  </Button>
                ) : null}
              </li>
            );
          })}
        </ul>
      </div>
    );
  }
  return (
    <p role="alert" className="text-sm font-medium" data-testid="job-workflow-error">
      {type === JOB_STATE_CONFLICT_TYPE
        ? t("jobs.workflow.conflict")
        : type === SELF_APPROVAL_TYPE
          ? t("jobs.workflow.selfApprovalForbidden")
          : t("jobs.workflow.failed")}
    </p>
  );
}

function rejectionCommentError(error: unknown) {
  return isApiError(error) ? error.errors?.find(({ pointer }) => pointer === "/comment") : undefined;
}

function RejectAction({
  approvalId,
  disabled,
  actions,
}: {
  approvalId: string;
  disabled: boolean;
  actions: WorkflowActions;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button
        type="button"
        variant="outline"
        data-testid="job-reject"
        className="disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100"
        disabled={disabled}
        onClick={() => setOpen(true)}
      >
        {t("jobs.workflow.actions.reject")}
      </Button>
      {open ? <RejectDialog approvalId={approvalId} actions={actions} onClose={() => setOpen(false)} /> : null}
    </>
  );
}

function RejectDialog({
  approvalId,
  actions,
  onClose,
}: {
  approvalId: string;
  actions: WorkflowActions;
  onClose: () => void;
}) {
  const { t, i18n } = useTranslation();
  const { busy } = actions;
  const [comment, setComment] = useState("");
  const [error, setError] = useState<unknown>(null);
  const value = comment.trim();
  const valid = value.length > 0 && [...value].length <= 1000;
  const fieldError = rejectionCommentError(error);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent data-testid="job-reject-dialog" className="p-5">
        <DialogTitle>{t("jobs.workflow.rejectTitle")}</DialogTitle>
        <DialogDescription>{t("jobs.workflow.rejectHint")}</DialogDescription>
        <form
          className="grid gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            if (!valid || busy) return;
            setError(null);
            actions.run(
              { action: "reject", approvalId, comment: value },
              {
                onError: (error) => {
                  if (isApiError(error) && error.type === JOB_STATE_CONFLICT_TYPE) {
                    onClose();
                    return;
                  }
                  setError(error);
                },
              },
            );
          }}
        >
          <Label htmlFor="job-reject-comment">{t("jobs.workflow.comment")}</Label>
          <Textarea
            id="job-reject-comment"
            data-testid="job-reject-comment"
            value={comment}
            required
            onChange={(event) => setComment(event.target.value)}
            aria-invalid={!!fieldError}
            aria-describedby={error ? "job-reject-error" : undefined}
          />
          {error ? (
            <p id="job-reject-error" role="alert" className="text-sm">
              {fieldError ? t(fieldErrorKey(i18n, fieldError.code)) : t("jobs.workflow.failed")}
            </p>
          ) : null}
          <div className="flex flex-wrap justify-end gap-2">
            <Button type="button" variant="outline" disabled={busy} onClick={onClose} data-testid="job-reject-cancel">
              {t("jobs.workflow.cancel")}
            </Button>
            <Button
              type="submit"
              variant="destructive"
              className="hover:bg-destructive dark:bg-destructive dark:text-background disabled:bg-muted disabled:text-muted-foreground dark:disabled:bg-muted hover:underline disabled:opacity-100"
              disabled={busy || !valid}
              data-testid="job-reject-confirm"
            >
              {t("jobs.workflow.actions.reject")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export function OpeningActions({
  job,
  opening,
  index,
  actions,
}: {
  job: Job;
  opening: Job["openings"][number];
  index: number;
  actions: WorkflowActions;
}) {
  const { t } = useTranslation();
  const options =
    job.status === "open" && opening.status === "open"
      ? (["fill", "cancel"] as const)
      : (job.status === "open" || job.status === "filled") && opening.status === "filled"
        ? (["reopen"] as const)
        : [];
  return options.map((action) => (
    <Button
      key={action}
      type="button"
      size="sm"
      variant="outline"
      disabled={actions.busy}
      onClick={() => actions.run({ action, openingId: opening.id })}
      data-testid={`job-opening-${action}-${index}`}
    >
      {t(`jobs.workflow.actions.${action}`)}
    </Button>
  ));
}
