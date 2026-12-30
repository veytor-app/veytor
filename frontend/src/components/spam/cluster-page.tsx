import { useRef, useState } from "react";

import { useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { ArrowLeft, Ungroup } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { stageName } from "@/components/pipeline/labels";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { pipelineKey } from "@/lib/pipeline/api";
import {
  reviewSpamCluster,
  type SpamMember,
  type SpamReview,
  similarityShare,
  spamClusterQuery,
  spamKey,
} from "@/lib/spam/api";

import { SpamReasons, SpamStatusBadge } from "./parts";

/** The most applications one review rejects (spec §8.6). */
const MAX_REJECT = 500;

type Notice =
  | { kind: "done"; rejected: number; kept: number }
  | { kind: "failed"; error: unknown; stale: string[]; offers: string[] };

export function SpamClusterPage({ cluster }: { cluster: string }) {
  const { unit } = useActiveBusinessUnit();
  return unit ? <Cluster key={`${unit.id}:${cluster}`} unit={unit.id} id={cluster} /> : null;
}

function BackToList() {
  const { t } = useTranslation();
  return (
    <Button asChild variant="ghost" size="sm">
      <Link to="/spam-review" data-testid="spam-back">
        <ArrowLeft size={16} strokeWidth={1.75} aria-hidden="true" />
        {t("spam.cluster.back")}
      </Link>
    </Button>
  );
}

function Cluster({ unit, id }: { unit: string; id: string }) {
  const { t, i18n } = useTranslation();
  const formatDate = useFormatDateTime();
  const me = useMe();
  const client = useQueryClient();
  const query = useInfiniteQuery(spamClusterQuery(unit, id));
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  // What the reviewer confirms is what was on screen when the dialog opened.
  const [confirming, setConfirming] = useState<SpamReview>();
  const [notice, setNotice] = useState<Notice>();
  const heading = useRef<HTMLDivElement>(null);
  const percent = new Intl.NumberFormat(i18n.language, { style: "percent" });

  const members = query.data?.pages.flatMap((page) => page.members) ?? [];
  const nameOf = (member: SpamMember) => member.candidate.display_name ?? t("pipeline.maskedCandidate");

  const review = useMutation({
    mutationFn: (body: SpamReview) => reviewSpamCluster(unit, id, body),
    onMutate: () => setNotice(undefined),
    onSuccess: (result) => {
      setSelected(new Set());
      setNotice({ kind: "done", rejected: result.rejected.length, kept: result.kept.length });
    },
    onError: (error) => {
      const reasons = isApiError(error) ? error.refusalReasons : undefined;
      const namesFor = (ids?: string[]) => {
        const refused = new Set(ids);
        return members.filter((member) => refused.has(member.application_id)).map(nameOf);
      };
      setNotice({
        kind: "failed",
        error,
        stale: namesFor(reasons?.stale),
        offers: namesFor(reasons?.offers),
      });
      // The members are read again, so the reviewer chooses from what is true now.
      setSelected(new Set());
    },
    onSettled: () => {
      heading.current?.focus();
      void client.invalidateQueries({ queryKey: pipelineKey(unit) });
      return client.invalidateQueries({ queryKey: spamKey(unit) });
    },
  });

  if (query.isPending) return <QueryLoading testId="spam-cluster-loading" label={t("spam.loading")} />;
  if (query.isError && isApiError(query.error) && query.error.status === 404) {
    // A group that was on screen is gone because it was merged or its candidates were erased.
    if (!query.data) return <NotFoundContent />;
    return (
      <div data-testid="spam-cluster-gone">
        <PageHeader title={t("spam.cluster.title")} />
        <EmptyState
          icon={Ungroup}
          title={t("spam.cluster.gone.title")}
          description={t("spam.cluster.gone.description")}
          action={<BackToList />}
        />
      </div>
    );
  }
  if (!query.data || (query.isError && isApiError(query.error) && query.error.status === 403)) {
    return (
      <QueryError
        error={query.error}
        testId="spam-cluster-error"
        message={t("spam.errors.load")}
        retryLabel={t("spam.retry")}
        onRetry={() => void query.refetch()}
      />
    );
  }

  const cluster = query.data.pages[0]?.cluster;
  if (!cluster) return null;
  const open = cluster.status === "open";
  const canReject = open && hasUnitPermission(me, unit, "applications.manage");
  const chosen = canReject ? members.filter((member) => selected.has(member.application_id)) : [];
  const busy = review.isPending;

  const toggle = (application: string, checked: boolean) =>
    setSelected((previous) => {
      const next = new Set(previous);
      if (checked) next.add(application);
      else next.delete(application);
      return next;
    });

  return (
    <div data-testid="spam-cluster-page">
      <div ref={heading} tabIndex={-1}>
        <PageHeader
          title={t("spam.cluster.title")}
          description={t("spam.cluster.description")}
          meta={
            <>
              <SpamStatusBadge status={cluster.status} testId="spam-cluster-status" />
              <SpamReasons reasons={cluster.reasons} />
            </>
          }
          actions={
            <>
              <BackToList />
              {open ? (
                <Button
                  variant="outline"
                  data-testid="spam-dismiss"
                  disabled={busy}
                  onClick={() => setConfirming({ decision: "dismiss", revision: cluster.revision, reject: [] })}
                >
                  {t("spam.cluster.dismiss")}
                </Button>
              ) : null}
              {canReject ? (
                <Button
                  data-testid="spam-reject"
                  className="disabled:bg-muted disabled:text-muted-foreground disabled:opacity-100"
                  disabled={busy || chosen.length === 0 || chosen.length > MAX_REJECT}
                  onClick={() =>
                    setConfirming({
                      decision: "confirm_spam",
                      revision: cluster.revision,
                      reject: chosen.map((member) => ({
                        application_id: member.application_id,
                        from_stage_id: member.current_stage.id,
                        expected_revision: member.revision,
                      })),
                    })
                  }
                >
                  {t("spam.cluster.reject")}
                </Button>
              ) : null}
            </>
          }
        />
      </div>
      {/* Always in the DOM, so screen readers announce the message when it appears. */}
      <div role="status">{notice ? <ReviewNotice notice={notice} /> : null}</div>
      <div className="bg-card shadow-card rounded-xl border">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b px-6 py-3">
          <p className="text-sm font-semibold tabular-nums" data-testid="spam-selected-count">
            {canReject
              ? t("spam.cluster.selected", { selected: chosen.length, count: cluster.member_count })
              : t("spam.applications", { count: cluster.member_count })}
          </p>
          {canReject ? (
            <div className="flex flex-wrap gap-2">
              <Button
                variant="outline"
                size="sm"
                data-testid="spam-select-all"
                disabled={busy}
                onClick={() => setSelected(new Set(members.map((member) => member.application_id)))}
              >
                {t("spam.cluster.selectAll")}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                data-testid="spam-select-none"
                className="disabled:text-muted-foreground disabled:opacity-100"
                disabled={busy || chosen.length === 0}
                onClick={() => setSelected(new Set())}
              >
                {t("spam.cluster.selectNone")}
              </Button>
            </div>
          ) : null}
        </div>
        {chosen.length > MAX_REJECT ? (
          <p className="bg-warning-subtle border-b px-6 py-3 text-sm">
            {t("spam.cluster.tooMany", { max: MAX_REJECT })}
          </p>
        ) : null}
        <Table data-testid="spam-members">
          <TableHeader>
            <TableRow>
              {canReject ? (
                <TableHead>
                  <span className="sr-only">{t("spam.columns.select")}</span>
                </TableHead>
              ) : null}
              <TableHead>{t("spam.columns.candidate")}</TableHead>
              <TableHead>{t("spam.columns.job")}</TableHead>
              <TableHead>{t("spam.columns.stage")}</TableHead>
              <TableHead>{t("spam.columns.applied")}</TableHead>
              <TableHead>{t("spam.columns.reasons")}</TableHead>
              <TableHead className="text-right">{t("spam.columns.similarity")}</TableHead>
              {open ? null : <TableHead>{t("spam.columns.outcome")}</TableHead>}
            </TableRow>
          </TableHeader>
          <TableBody>
            {members.map((member) => {
              const name = nameOf(member);
              return (
                <TableRow
                  key={member.application_id}
                  data-testid={`spam-member-${member.application_id}`}
                  data-state={selected.has(member.application_id) && canReject ? "selected" : undefined}
                >
                  {canReject ? (
                    <TableCell>
                      <Checkbox
                        data-testid={`spam-select-${member.application_id}`}
                        aria-label={t("spam.cluster.select", { name })}
                        checked={selected.has(member.application_id)}
                        disabled={busy}
                        onCheckedChange={(checked) => toggle(member.application_id, checked === true)}
                      />
                    </TableCell>
                  ) : null}
                  <TableCell className="min-w-48 whitespace-normal">
                    <span className="flex items-center gap-3">
                      <PersonAvatar id={member.candidate.id} name={member.candidate.display_name} />
                      <Button asChild variant="link" className="h-auto min-w-0 shrink p-0 text-start whitespace-normal">
                        <Link
                          to="/jobs/$jobId/pipeline"
                          params={{ jobId: member.job.id }}
                          search={{ application: member.application_id }}
                          data-testid={`spam-open-${member.application_id}`}
                        >
                          <bdi className="min-w-0 wrap-anywhere" {...USER_CONTENT}>
                            {name}
                          </bdi>
                        </Link>
                      </Button>
                    </span>
                  </TableCell>
                  <TableCell className="min-w-40 whitespace-normal">
                    <bdi {...USER_CONTENT}>{member.job.title}</bdi>
                  </TableCell>
                  <TableCell data-testid="spam-member-stage">{stageName(t, member.current_stage)}</TableCell>
                  <TableCell className="tabular-nums">{formatDate(member.applied_at)}</TableCell>
                  <TableCell className="min-w-44 whitespace-normal">
                    <SpamReasons reasons={member.reasons} />
                  </TableCell>
                  <TableCell className="text-right tabular-nums" data-testid="spam-member-similarity">
                    {member.similarity === null ? (
                      <span className="text-muted-foreground">{t("spam.cluster.noSimilarity")}</span>
                    ) : (
                      percent.format(similarityShare(member.similarity))
                    )}
                  </TableCell>
                  {open ? null : <TableCell>{member.outcome ? t(`spam.outcomes.${member.outcome}`) : null}</TableCell>}
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
        {query.hasNextPage ? (
          <div className="border-t p-3">
            <Button
              variant="outline"
              size="sm"
              data-testid="spam-members-more"
              disabled={query.isFetchingNextPage}
              onClick={() => void query.fetchNextPage()}
            >
              {t("spam.cluster.more")}
            </Button>
          </div>
        ) : null}
      </div>
      <ConfirmReview
        review={confirming}
        cancel={() => setConfirming(undefined)}
        confirm={(body) => {
          setConfirming(undefined);
          review.mutate(body);
        }}
      />
    </div>
  );
}

function ConfirmReview({
  review,
  cancel,
  confirm,
}: {
  review: SpamReview | undefined;
  cancel: () => void;
  confirm: (review: SpamReview) => void;
}) {
  const { t } = useTranslation();
  const reject = review?.decision === "confirm_spam";
  return (
    <AlertDialog
      open={review !== undefined}
      onOpenChange={(open) => {
        if (!open) cancel();
      }}
    >
      {/* A quick reopen during the exit animation can mount the overlay after the content. */}
      <AlertDialogContent className="z-[51]" data-testid="spam-confirm">
        <AlertDialogHeader>
          <AlertDialogTitle>
            {reject ? t("spam.confirm.rejectTitle", { count: review.reject.length }) : t("spam.confirm.dismissTitle")}
          </AlertDialogTitle>
          <AlertDialogDescription>
            {reject ? t("spam.confirm.rejectDescription") : t("spam.confirm.dismissDescription")}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel data-testid="spam-confirm-cancel">{t("spam.confirm.cancel")}</AlertDialogCancel>
          <AlertDialogAction
            data-testid="spam-confirm-accept"
            onClick={() => {
              if (review) confirm(review);
            }}
          >
            {reject ? t("spam.cluster.reject") : t("spam.cluster.dismiss")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function reviewError(error: unknown) {
  if (isWriteOutcomeUnknown(error)) return "spam.errors.unconfirmed";
  switch (isApiError(error) ? error.type : undefined) {
    case "urn:talvoro:problem:spam-cluster-changed":
      return "spam.errors.changed";
    case "urn:talvoro:problem:spam-cluster-reviewed":
      return "spam.errors.reviewed";
    case "urn:talvoro:problem:stage-conflict":
      return "spam.errors.stageConflict";
    case "urn:talvoro:problem:offer-live":
      return "spam.errors.offerLive";
    case "urn:talvoro:problem:candidate-anonymized":
      return "spam.errors.anonymized";
    case "urn:talvoro:problem:forbidden":
      return "spam.errors.forbidden";
    default:
      return "spam.errors.review";
  }
}

function ReviewNotice({ notice }: { notice: Notice }) {
  const { t } = useTranslation();
  if (notice.kind === "done") {
    return (
      <p className="bg-card shadow-card mb-4 rounded-xl border p-4 text-sm" data-testid="spam-review-done">
        {t("spam.done.rejected", { count: notice.rejected })} {t("spam.done.kept", { count: notice.kept })}
      </p>
    );
  }
  return (
    <div className="bg-warning-subtle mb-4 rounded-xl border p-4 text-sm" data-testid="spam-review-error">
      {notice.stale.length === 0 && notice.offers.length === 0 && t(reviewError(notice.error))}
      {notice.stale.length > 0 && (
        <p data-testid="spam-review-stale">
          {t("spam.errors.stageConflict")}{" "}
          <bdi className="font-semibold" {...USER_CONTENT}>
            {notice.stale.join(", ")}
          </bdi>
        </p>
      )}
      {notice.offers.length > 0 && (
        <p data-testid="spam-review-offers">
          {t("spam.errors.offerLive")}{" "}
          <bdi className="font-semibold" {...USER_CONTENT}>
            {notice.offers.join(", ")}
          </bdi>
        </p>
      )}
    </div>
  );
}
