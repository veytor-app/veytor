import { useCallback, useEffect, useId, useRef, useState } from "react";

import { type QueryClient, useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Check, Info, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { JobDetails } from "@/components/jobs/job-details";
import { JobNotReady } from "@/components/jobs/job-not-ready";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import { refreshActive } from "@/lib/background-reads";
import {
  cancelGateProposal,
  confirmGateProposal,
  expiredGateProposalIds,
  GATE_PROPOSALS_QUERY_KEY,
  GATE_SUBJECTS,
  type GateProposal,
  gateProposalsQueryOptions,
  isKnownGate,
  leftProposals,
  nextReadDelay,
  type ProposalRefusal,
  proposalFailure,
  refreshAfterDecision,
} from "@/lib/gate-proposals";
import { jobQueryOptions } from "@/lib/jobs/api";
import { JOB_NOT_READY_TYPE } from "@/lib/jobs/workflow";
import { assertOnline, isNotSent } from "@/lib/not-sent";

import { ConfirmAction, type ConfirmRequest } from "./confirm-action";
import { DECISIONS_SECTION_ID } from "./playground";
import { ErrorText, Section } from "./shared";
import { CODE_CLASSES, USER_CONTENT } from "./user-content";

/** What happened to a proposal. It stays on screen after the list no longer has the row. */
type Notice = {
  id: string;
  text: string;
  problem: boolean;
  /** It says why the row may be gone, so the row leaving adds nothing. */
  explains: boolean;
};

/** The refusals after which the server no longer holds the proposal as pending. */
const CLOSING_REFUSALS: ReadonlySet<ProposalRefusal> = new Set(["stale", "expired", "used", "gone"]);

/** The name of what a proposal decides, as its row showed it. */
function subjectName(queryClient: QueryClient, proposal: GateProposal) {
  if (!isKnownGate(proposal.gate)) return proposal.subject_id;
  const { queryKey } = GATE_SUBJECTS.job_approval(proposal);
  return queryClient.getQueryData(queryKey)?.title ?? proposal.subject_id;
}

/** A refusal in words that say which proposal it is about. */
function useRefusalText() {
  const { t } = useTranslation();
  return useCallback(
    (refusal: ProposalRefusal, proposal: GateProposal, name: string) =>
      t(`settings.mcp.decisions.refusals.${refusal}`, {
        proposal: t(`settings.mcp.decisions.proposal.${proposal.decision === "reject" ? "reject" : "approve"}`, {
          name,
        }),
      }),
    [t],
  );
}

/** "Decisions waiting for you" (spec §9 S5 item 6). */
export function DecisionsSection() {
  const { t } = useTranslation();
  const refusalText = useRefusalText();
  const queryClient = useQueryClient();
  const proposals = useInfiniteQuery(gateProposalsQueryOptions());
  const [notices, setNotices] = useState<Notice[]>([]);
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const items = proposals.data?.pages.flatMap((page) => page.items) ?? [];
  // Proposals this view decided itself, or was told are closed: their leaving needs no message.
  const decided = useRef(new Set<string>());
  const shown = useRef<GateProposal[]>([]);

  // The row this view last answered, where it was, and the pages and time of the last read: focus
  // moves on from there once the row is gone.
  const answered = useRef<{ id: string; index: number; pages: number; readAt: number } | null>(null);
  const list = useRef<HTMLUListElement>(null);

  const notify = useCallback(
    (id: string, text: string, problem = true, explains = false) =>
      setNotices((current) => [...current.filter((notice) => notice.id !== id), { id, text, problem, explains }]),
    [],
  );

  const dismiss = useCallback(
    (id: string) => setNotices((current) => current.filter((notice) => notice.id !== id)),
    [],
  );

  // A row that left the list without this view deciding it. The list does not say why, and this
  // computer's clock cannot: the server says whether it expired.
  useEffect(() => {
    if (!proposals.data) return;
    const current = proposals.data.pages.flatMap((page) => page.items);
    const gone = leftProposals(shown.current, current, proposals.hasNextPage)
      .filter((item) => !decided.current.has(item.id))
      // The name is read now: the cache may drop it while the server answers.
      .map((proposal) => ({ proposal, name: subjectName(queryClient, proposal) }));
    shown.current = current;
    if (gone.length === 0) return;
    void expiredGateProposalIds()
      .catch(() => new Set<string>())
      .then((expired) => {
        setNotices((notices) =>
          gone.reduce((result, { proposal, name }) => {
            const { id } = proposal;
            // This view may have decided it, or said why, while the server answered.
            if (decided.current.has(id) || result.some((notice) => notice.id === id && notice.explains)) return result;
            const problem = expired.has(id);
            const text = problem
              ? refusalText("expired", proposal, name)
              : t("settings.mcp.decisions.left", {
                  proposal: t(
                    `settings.mcp.decisions.proposal.${proposal.decision === "reject" ? "reject" : "approve"}`,
                    {
                      name,
                    },
                  ),
                });
            return [...result.filter((notice) => notice.id !== id), { id, text, problem, explains: true }];
          }, notices),
        );
      });
  }, [proposals.data, proposals.hasNextPage, queryClient, refusalText, t]);

  // Reads again when a proposal on screen expires. Nobody asked for this read, so it must not
  // extend the session. Its failure shows with the query.
  const overdueReads = useRef({ ids: "", count: 0 });
  // An unchanged list keeps its data, so the time of the last read is what sets the next one. A
  // failed read changes only the time of the error.
  const lastReadAt = Math.max(proposals.dataUpdatedAt, proposals.errorUpdatedAt);
  useEffect(() => {
    if (!lastReadAt || !proposals.data) return;
    const listed = proposals.data.pages.flatMap((page) => page.items);
    const now = Date.now();
    const overdue = listed.filter((item) => Date.parse(item.expires_at) <= now);
    const ids = overdue.map((item) => item.id).join();
    if (overdueReads.current.ids !== ids) overdueReads.current = { ids, count: 0 };
    const delay = nextReadDelay(
      listed.map((item) => Date.parse(item.expires_at)),
      now,
      overdueReads.current.count,
    );
    if (delay === undefined) return;
    const timer = setTimeout(() => {
      overdueReads.current.count += 1;
      void refreshActive(queryClient, GATE_PROPOSALS_QUERY_KEY).catch(() => undefined);
    }, delay);
    return () => clearTimeout(timer);
  }, [proposals.data, lastReadAt, queryClient]);

  // An answered row takes keyboard focus with it: put it on the row now in its place, else on the
  // section. Focus that the person has moved elsewhere stays there.
  useEffect(() => {
    const target = answered.current;
    if (!target) return;
    if (items.some((item) => item.id === target.id)) {
      // A read that succeeded since the answer kept the row: a later departure must not move focus.
      // A read that failed or never ran says nothing about the row, and nor does "Load more", which
      // only adds a page.
      const pages = proposals.data?.pages.length ?? 0;
      if (pages > target.pages) Object.assign(target, { pages, readAt: proposals.dataUpdatedAt });
      else if (proposals.dataUpdatedAt > target.readAt) answered.current = null;
      return;
    }
    if (confirm) return;
    answered.current = null;
    if (document.activeElement && document.activeElement !== document.body) return;
    const rows = list.current?.querySelectorAll<HTMLElement>("[data-proposal]");
    const next = rows?.[Math.min(target.index, rows.length - 1)];
    (next ?? document.getElementById(DECISIONS_SECTION_ID))?.focus();
  });

  return (
    <Section id={DECISIONS_SECTION_ID} testId="mcp-decisions" title={t("settings.mcp.decisions.title")} tabIndex={-1}>
      {/* Mounted while empty: a live region that arrives with its content is often not announced. */}
      <ul
        className={notices.length > 0 ? "flex flex-col gap-2" : "sr-only"}
        aria-live="polite"
        data-testid="mcp-decision-notices"
      >
        {notices.map((notice) => (
          <li
            key={notice.id}
            data-testid="mcp-decision-notice"
            className={`bg-card flex items-start gap-2 rounded-md border p-3 text-sm ${notice.problem ? "border-destructive" : ""}`}
          >
            <Info size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            <span className="min-w-0 flex-1">{notice.text}</span>
            <Button
              variant="ghost"
              size="icon"
              className="-my-2 shrink-0"
              aria-label={t("settings.mcp.decisions.dismiss")}
              onClick={() => dismiss(notice.id)}
            >
              <X size={16} strokeWidth={1.75} aria-hidden="true" />
            </Button>
          </li>
        ))}
      </ul>
      {proposals.isPending ? <QueryLoading testId="mcp-decisions-loading" label={t("settings.mcp.loading")} /> : null}
      {proposals.isError ? (
        <QueryError
          error={proposals.error}
          testId="mcp-decisions-error"
          message={t("settings.mcp.decisions.loadFailed")}
          retryLabel={t("settings.mcp.retry")}
          onRetry={() => void proposals.refetch()}
        />
      ) : null}
      {proposals.data && items.length === 0 && !proposals.hasNextPage ? (
        <p className="text-muted-foreground text-sm" data-testid="mcp-decisions-empty">
          {t("settings.mcp.decisions.empty")}
        </p>
      ) : null}
      {items.length > 0 ? (
        <ul ref={list} className="bg-card divide-y shadow-card rounded-xl border">
          {items.map((proposal, index) => (
            <ProposalRow
              key={proposal.id}
              proposal={proposal}
              ask={setConfirm}
              notify={notify}
              decided={decided.current}
              answering={() => {
                const read = queryClient.getQueryState(gateProposalsQueryOptions().queryKey);
                answered.current = {
                  id: proposal.id,
                  index,
                  pages: read?.data?.pages.length ?? 0,
                  readAt: read?.dataUpdatedAt ?? 0,
                };
              }}
            />
          ))}
        </ul>
      ) : null}
      {proposals.hasNextPage ? (
        <Button
          variant="outline"
          size="sm"
          className="self-start"
          data-testid="mcp-decisions-more"
          disabled={proposals.isFetchingNextPage}
          onClick={() => void proposals.fetchNextPage()}
        >
          {t("settings.mcp.decisions.more")}
        </Button>
      ) : null}
      <ConfirmAction request={confirm} onClose={() => setConfirm(null)} />
    </Section>
  );
}

function ProposalRow({
  proposal,
  ask,
  notify,
  decided,
  answering,
}: {
  proposal: GateProposal;
  ask: (request: ConfirmRequest) => void;
  notify: (id: string, text: string, problem?: boolean, explains?: boolean) => void;
  decided: Set<string>;
  answering: () => void;
}) {
  const refusalText = useRefusalText();
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const known = isKnownGate(proposal.gate);
  // The job page reads from the active unit, so the link selects the proposal's unit.
  const { units, select } = useActiveBusinessUnit();
  const linked = known && units.some((unit) => unit.id === proposal.business_unit_id);
  const subject = useQuery({ ...GATE_SUBJECTS.job_approval(proposal), enabled: known });
  const name = subject.data ?? proposal.subject_id;
  // Nobody confirms what they could not read: a job that is not read yet, or a gate this version
  // does not know.
  const unread = !known || subject.data === undefined;
  const unknownGateNote = useId();
  const decision = proposal.decision === "reject" ? "reject" : "approve";
  const expires = new Intl.DateTimeFormat(i18n.language, { dateStyle: "short", timeStyle: "short" });

  /**
   * Sends the person's answer. A refusal that no retry can change, and a lost answer, become a
   * notice and read the list again; anything else is thrown to the caller.
   */
  const send = async (write: () => Promise<void>, done: string) => {
    try {
      assertOnline();
      await write();
    } catch (error) {
      const failure = isNotSent(error) ? "retry" : proposalFailure(error);
      if (failure === "retry") throw error;
      if (failure !== "unknown" && CLOSING_REFUSALS.has(failure)) decided.add(proposal.id);
      answering();
      notify(
        proposal.id,
        failure === "unknown"
          ? t("settings.mcp.decisions.unconfirmed", { name })
          : refusalText(failure, proposal, name),
        true,
        true,
      );
      void refreshAfterDecision(queryClient, proposal);
      return;
    }
    decided.add(proposal.id);
    answering();
    notify(proposal.id, done, false, true);
    await refreshAfterDecision(queryClient, proposal);
  };

  const cancel = useMutation({
    mutationFn: () =>
      send(() => cancelGateProposal(proposal.id), t("settings.mcp.decisions.noLongerWaiting", { name })),
    onError: (error) =>
      notify(proposal.id, t(isNotSent(error) ? "errors.notSent" : "settings.mcp.decisions.cancelFailed")),
    networkMode: "always",
  });
  const confirming = useMutation({
    mutationFn: () =>
      send(() => confirmGateProposal(proposal.id), t(`settings.mcp.decisions.done.${decision}`, { name })),
    networkMode: "always",
  });
  const busy = cancel.isPending || confirming.isPending;

  return (
    <li
      className="focus-visible:ring-ring flex flex-wrap items-start gap-3 p-3 outline-none focus-visible:ring-2 focus-visible:ring-inset"
      data-testid="mcp-decision-row"
      data-proposal={proposal.id}
      tabIndex={-1}
    >
      <div className="flex min-w-0 flex-1 basis-64 flex-col gap-1">
        <div className="flex flex-wrap items-center gap-2">
          <Badge variant={decision === "reject" ? "secondary" : "outline"} className="font-normal">
            {t(`settings.mcp.decisions.decision.${decision}`)}
          </Badge>
          <span className="font-medium break-words" data-testid="mcp-decision-subject" {...USER_CONTENT}>
            {name}
          </span>
        </div>
        <dl className="text-muted-foreground flex flex-wrap gap-x-4 gap-y-1 text-xs">
          <div className="flex gap-1">
            <dt className="sr-only">{t("settings.mcp.decisions.gate")}</dt>
            <dd>{known ? t(`settings.mcp.decisions.gates.${proposal.gate as "job_approval"}`) : proposal.gate}</dd>
          </div>
          <div className="flex gap-1">
            <dt>{t("settings.mcp.decisions.proposedBy")}</dt>
            <dd data-testid="mcp-decision-key">
              {proposal.via_key_prefix ? (
                <span className={CODE_CLASSES} {...USER_CONTENT}>
                  {proposal.via_key_prefix}
                </span>
              ) : (
                t("settings.mcp.decisions.playground")
              )}
            </dd>
          </div>
          <div className="flex gap-1">
            <dt>{t("settings.mcp.decisions.expires")}</dt>
            <dd>
              <time dateTime={proposal.expires_at} className={CODE_CLASSES} {...USER_CONTENT}>
                {expires.format(new Date(proposal.expires_at))}
              </time>
            </dd>
          </div>
        </dl>
        {proposal.comment ? (
          <p className="text-sm break-words whitespace-pre-wrap" data-testid="mcp-decision-comment" {...USER_CONTENT}>
            {proposal.comment}
          </p>
        ) : null}
        {linked ? (
          <Link
            to="/jobs/$jobId"
            params={{ jobId: proposal.subject_id }}
            className="focus-visible:ring-ring self-start rounded-md text-sm underline underline-offset-4 outline-none focus-visible:ring-2"
            data-testid="mcp-decision-job-link"
            aria-label={t("settings.mcp.decisions.viewJobLabel", { name })}
            onClick={() => select(proposal.business_unit_id)}
          >
            {t("settings.mcp.decisions.viewJob")}
          </Link>
        ) : null}
        {known ? null : (
          <p id={unknownGateNote} className="text-sm" data-testid="mcp-decision-unknown-gate">
            {t("settings.mcp.decisions.unknownGate")}
          </p>
        )}
        {known && unread && subject.isError ? (
          <div className="flex flex-wrap items-center gap-2">
            <ErrorText testId="mcp-decision-job-error">{t("settings.mcp.decisions.jobFailed")}</ErrorText>
            <Button variant="outline" size="sm" onClick={() => void subject.refetch()}>
              {t("settings.mcp.retry")}
            </Button>
          </div>
        ) : null}
      </div>
      <div className="flex gap-2">
        <Button
          variant="outline"
          size="sm"
          disabled={busy}
          data-testid="mcp-decision-cancel"
          aria-label={t("settings.mcp.decisions.cancelLabel", { name })}
          onClick={() => cancel.mutate()}
        >
          {t("settings.mcp.decisions.cancel")}
        </Button>
        <Button
          size="sm"
          disabled={busy || unread}
          data-testid="mcp-decision-confirm"
          aria-label={t("settings.mcp.decisions.confirmLabel", { name })}
          aria-describedby={known ? undefined : unknownGateNote}
          onClick={() =>
            ask({
              testId: "mcp-decision-dialog",
              // A job can have a new title since the row read it, so only the dialog's own read names it.
              title: t(`settings.mcp.decisions.dialog.${decision}.jobTitle`),
              description: t(`settings.mcp.decisions.dialog.${decision}.jobDescription`),
              body: {
                label: t("settings.mcp.decisions.jobContent"),
                content: (setReady) => <JobReview proposal={proposal} onReady={setReady} />,
              },
              confirm: t(`settings.mcp.decisions.dialog.${decision}.confirm`),
              destructive: decision === "reject",
              run: () => confirming.mutateAsync(),
              errorMessage: () => t("settings.mcp.decisions.confirmFailed"),
              errorDetail: (error) => {
                if (!isApiError(error) || error.type !== JOB_NOT_READY_TYPE) return null;
                const job = queryClient.getQueryData(GATE_SUBJECTS.job_approval(proposal).queryKey);
                return <JobNotReady error={error} job={job} title={t("settings.mcp.decisions.notReady")} />;
              },
            })
          }
        >
          <Check size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.mcp.decisions.confirm")}
        </Button>
      </div>
    </li>
  );
}

/**
 * What the person decides on: the proposal's comment and the job, as its own page shows it. The job
 * is read again each time, and nothing can be confirmed until that read succeeds.
 */
function JobReview({ proposal, onReady }: { proposal: GateProposal; onReady: (ready: boolean) => void }) {
  const { t } = useTranslation();
  const job = useQuery({
    ...jobQueryOptions(proposal.business_unit_id, proposal.subject_id),
    refetchOnMount: "always",
  });
  const read = job.isFetchedAfterMount && !job.isError ? job.data : undefined;
  const ready = read !== undefined;
  useEffect(() => onReady(ready), [ready, onReady]);

  return (
    <div className="flex flex-col gap-4">
      {/* Above the comment: a long comment must not push the title out of view. */}
      {read ? (
        <h3
          className="font-heading text-base font-semibold break-words"
          data-testid="mcp-decision-dialog-job-title"
          {...USER_CONTENT}
        >
          {read.title}
        </h3>
      ) : null}
      {proposal.comment ? (
        <div className="flex flex-col gap-1">
          <span className="text-muted-foreground text-xs">{t("settings.mcp.decisions.comment")}</span>
          <p
            className="text-sm break-words whitespace-pre-wrap"
            data-testid="mcp-decision-dialog-comment"
            {...USER_CONTENT}
          >
            {proposal.comment}
          </p>
        </div>
      ) : null}
      {read ? (
        <JobDetails job={read} />
      ) : job.isError && !job.isFetching ? (
        <QueryError
          error={job.error}
          testId="mcp-decision-dialog-job-error"
          message={t("settings.mcp.decisions.jobFailed")}
          retryLabel={t("settings.mcp.retry")}
          onRetry={() => void job.refetch()}
        />
      ) : (
        <QueryLoading testId="mcp-decision-dialog-job-loading" label={t("settings.mcp.loading")} />
      )}
    </div>
  );
}
