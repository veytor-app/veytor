import { useEffect, useState } from "react";

import { focusManager, keepPreviousData, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { createColumnHelper, flexRender, getCoreRowModel, useReactTable } from "@tanstack/react-table";

import { ArrowLeft } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { stageName } from "@/components/pipeline/labels";
import { ConsentStatusBadge } from "@/components/privacy/consent-status-badge";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { refreshActive } from "@/lib/background-reads";
import { jobQueryOptions } from "@/lib/jobs/api";
import {
  activePreview,
  isRankingUnavailable,
  type MatchSettings,
  type MatchWeights,
  matchSettingsQuery,
  type RankingView,
  rankingKey,
  rankingQuery,
} from "@/lib/match-ranking";
import { FIT_POLL_MS } from "@/lib/matching-fit";
import { stagesQuery } from "@/lib/pipeline/api";
import { keepsContent } from "@/lib/resume-matching";

import { FitBadge } from "./fit-badge";
import { MatchSettingsPanel } from "./match-settings";

type Ranked = components["schemas"]["RankedApplication"];
type Candidate = Ranked["candidate"];

const ALL_STAGES = "all";
const PREVIEW_DELAY_MS = 250;

type Props = { job: string; view: RankingView; changeView: (view: RankingView) => void };

/** `/jobs/{job_id}/matches` (spec §9 S5 AC 4 and 5): a ranked view beside the board, never its order. */
export function MatchesPage(props: Props) {
  const { unit } = useActiveBusinessUnit();
  return unit ? <UnitMatches key={`${unit.id}:${props.job}`} unit={unit.id} {...props} /> : null;
}

function useDebounced<T>(value: T): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => setSettled(value), PREVIEW_DELAY_MS);
    return () => clearTimeout(timer);
  }, [value]);
  return settled;
}

// Automatic reads go through `refreshActive`, which marks them so they never extend the session.
/** Nothing announces an erasure to an open ranking, so it reads again by itself. */
const RANKING_REFRESH_MS = 60_000;

/** Reads the ranking again every `every` milliseconds, or never for `null`. */
function useRepeatedReads(unit: string, job: string, every: number | null) {
  const client = useQueryClient();
  useEffect(() => {
    if (every === null) return;
    const timer = setInterval(() => {
      const key = rankingKey(unit, job);
      // A hidden page reads nothing; the read on focus catches up.
      if (focusManager.isFocused() && !client.isFetching({ queryKey: key }))
        void refreshActive(client, key).catch(() => undefined);
    }, every);
    return () => clearInterval(timer);
  }, [client, unit, job, every]);
}

function UnitMatches({ unit, job, view, changeView }: Props & { unit: string }) {
  const { t } = useTranslation();
  const me = useMe();
  const [draft, setDraft] = useState<MatchWeights | null>(null);
  // `undefined` while the panel's level is the stored one.
  const [level, setLevel] = useState<MatchSettings["seniority_level"] | undefined>(undefined);
  const [savedAt, setSavedAt] = useState(0);
  // The title's read carries no background mark, so it never runs by itself.
  const details = useQuery({ ...jobQueryOptions(unit, job), refetchOnWindowFocus: false, refetchOnReconnect: false });
  const stages = useQuery(stagesQuery(unit, job));
  const settings = useQuery(matchSettingsQuery(unit, job));
  // An error that may pass keeps the panel, with the edits it holds. A refusal removes it, and
  // the edited weights go with it: a later read must not bring back only a part of the edit.
  const stored = settings.isError && !keepsContent(settings) ? undefined : settings.data;
  if (settings.isError && !stored && (draft || level !== undefined)) {
    setDraft(null);
    setLevel(undefined);
  }
  const settled = useDebounced(draft);
  const storedLevel = stored?.seniority_level ?? null;
  const preview =
    draft && settled ? activePreview(settled, storedLevel, level === undefined ? storedLevel : level) : undefined;
  // A preview's weights live only in this page, so its pages do too: the URL never holds their cursor.
  const [previewPage, setPreviewPage] = useState<RankingView>({});
  const previewed = previewPage.stage === view.stage ? previewPage : { stage: view.stage };
  const shown = draft ? previewed : view;
  const move = (next: RankingView) => {
    if (draft && next.stage === view.stage) setPreviewPage(next);
    else {
      setPreviewPage({});
      changeView(next);
    }
  };
  const ranking = useQuery({ ...rankingQuery(unit, job, shown, preview), placeholderData: keepPreviousData });
  const unavailable = isRankingUnavailable(ranking.error);
  // A table read before the last save shows the old order, so a failed re-read is said.
  // An error kept from before the save says nothing about the read that follows it.
  const outdated = ranking.dataUpdatedAt < savedAt && ranking.errorUpdatedAt >= savedAt;
  const pending = (ranking.data?.pending_count ?? 0) > 0;
  // A `503` is not repeated by itself.
  useRepeatedReads(unit, job, unavailable ? null : pending ? FIT_POLL_MS : RANKING_REFRESH_MS);

  // A cursor belongs to the order it was read in, so new weights start at the first page.
  const changeDraft = (weights: MatchWeights | null) => {
    setDraft(weights);
    setPreviewPage({});
    if (view.cursor || view.unscored) changeView({ stage: view.stage });
  };
  const changeLevel = (next: MatchSettings["seniority_level"] | undefined) => {
    setLevel(next);
    setPreviewPage({});
  };

  return (
    <div data-testid="page-matches" className="min-w-0">
      <div className="mb-4">
        <Button asChild variant="ghost" size="sm" className="-ml-2">
          <Link to="/jobs/$jobId" params={{ jobId: job }} data-testid="matches-back">
            <ArrowLeft size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("jobs.matching.back")}
          </Link>
        </Button>
      </div>
      <PageHeader
        title={details.data ? <bdi {...USER_CONTENT}>{details.data.title}</bdi> : t("jobs.matching.title")}
        description={t("jobs.matching.description")}
      />
      <div className="grid gap-6 xl:grid-cols-[minmax(0,1fr)_20rem]">
        <div className="flex min-w-0 flex-col gap-4">
          <div className="flex flex-wrap items-center gap-3">
            <Select
              value={view.stage ?? ALL_STAGES}
              onValueChange={(value) => move(value === ALL_STAGES ? {} : { stage: value })}
            >
              <SelectTrigger aria-label={t("jobs.matching.stage")} className="w-52" data-testid="matches-stage">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={ALL_STAGES} data-testid="matches-stage-all">
                  {t("jobs.matching.allStages")}
                </SelectItem>
                {stages.data?.items.map((stage) => (
                  <SelectItem key={stage.id} value={stage.id} data-testid={`matches-stage-${stage.id}`}>
                    {stageName(t, stage)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {ranking.data?.preview ? (
              <p role="status" className="text-muted-foreground text-sm" data-testid="matches-preview">
                {t("jobs.matching.preview")}
              </p>
            ) : null}
            {ranking.data && ranking.data.pending_count > 0 ? (
              <p role="status" className="text-sm" data-testid="matches-pending">
                {t("jobs.matching.pendingCount", { count: ranking.data.pending_count })}
              </p>
            ) : null}
          </div>
          {/* A failed background read keeps the table that is already on the screen. After a
              `503` nothing reads again by itself, and after a save the table is the old one, so
              the error and its retry show above it. */}
          {ranking.isError && (!ranking.data || unavailable || outdated) ? (
            <QueryError
              error={ranking.error}
              testId="matches-error"
              message={t("jobs.matching.loadFailed")}
              retryLabel={t("jobs.matching.retry")}
              onRetry={() => void ranking.refetch()}
            />
          ) : null}
          {/* A cursor from an old order is refused, and Retry would send it again. */}
          {(shown.cursor || shown.unscored) && isApiError(ranking.error) && ranking.error.status === 400 ? (
            <Button
              size="sm"
              variant="outline"
              className="self-start"
              onClick={() => move({ stage: view.stage })}
              data-testid="matches-error-first-page"
            >
              {t("jobs.matching.pages.first")}
            </Button>
          ) : null}
          {ranking.data ? (
            <Ranking
              data={ranking.data}
              stageOf={(id) =>
                stageName(
                  t,
                  stages.data?.items.find((stage) => stage.id === id),
                )
              }
              job={job}
              view={shown}
              changeView={move}
            />
          ) : ranking.isError ? null : (
            <QueryLoading testId="matches-loading" label={t("jobs.matching.loading")} />
          )}
        </div>
        {stored ? (
          <MatchSettingsPanel
            unit={unit}
            job={job}
            stored={stored}
            draft={draft}
            onDraft={changeDraft}
            level={level}
            onLevel={changeLevel}
            onSaved={() => setSavedAt(Date.now())}
            canManage={hasUnitPermission(me, unit, "jobs.manage")}
          />
        ) : settings.isError ? (
          <QueryError
            error={settings.error}
            testId="match-settings-load-error"
            message={t("jobs.matching.settings.loadFailed")}
            retryLabel={t("jobs.matching.retry")}
            onRetry={() => void settings.refetch()}
          />
        ) : (
          <QueryLoading testId="match-settings-loading" label={t("jobs.matching.settings.loading")} />
        )}
      </div>
    </div>
  );
}

function CandidateLink({ candidate, job, application }: { candidate: Candidate; job: string; application: string }) {
  const { t } = useTranslation();
  return (
    <Link
      to="/jobs/$jobId/pipeline"
      params={{ jobId: job }}
      search={{ application }}
      className="font-medium break-words underline-offset-4 hover:underline"
      data-testid={`matches-open-${application}`}
    >
      {candidate.anonymized ? (
        t("pipeline.anonymizedCandidate")
      ) : candidate.full_name === null ? (
        t("pipeline.maskedCandidate")
      ) : (
        <bdi {...USER_CONTENT}>{candidate.full_name}</bdi>
      )}
    </Link>
  );
}

declare module "@tanstack/react-table" {
  interface ColumnMeta<TData, TValue> {
    className?: string;
  }
}

const column = createColumnHelper<Ranked>();

function Ranking({
  data,
  stageOf,
  job,
  view,
  changeView,
}: {
  data: components["schemas"]["JobRanking"];
  stageOf: (stage: string) => string;
  job: string;
  view: RankingView;
  changeView: (view: RankingView) => void;
}) {
  const { t } = useTranslation();
  const table = useReactTable({
    data: data.items,
    getCoreRowModel: getCoreRowModel(),
    getRowId: (row) => row.application_id,
    columns: [
      column.accessor("candidate", {
        header: () => t("jobs.matching.columns.candidate"),
        cell: ({ row }) => (
          <div className="flex flex-col whitespace-normal">
            <CandidateLink candidate={row.original.candidate} job={job} application={row.original.application_id} />
            {/* A phone has no room for the stage column. */}
            <span className="text-muted-foreground text-xs sm:hidden">{stageOf(row.original.stage_id)}</span>
          </div>
        ),
      }),
      column.accessor("stage_id", {
        header: () => t("jobs.matching.columns.stage"),
        cell: ({ getValue }) => stageOf(getValue()),
        meta: { className: "hidden sm:table-cell" },
      }),
      column.accessor("fit", {
        header: () => t("jobs.matching.columns.score"),
        // The consent stands beside the score: only a candidate with an active consent is scored (spec §7.6).
        cell: ({ row }) => (
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
            <FitBadge fit={row.original.fit} testId={`matches-score-${row.original.application_id}`} />
            <span className="text-muted-foreground inline-flex items-center gap-1 text-xs">
              {t("jobs.matching.consentShort")}
              <ConsentStatusBadge status="active" testId={`matches-consent-${row.original.application_id}`} />
            </span>
          </div>
        ),
      }),
    ],
  });
  const paged = view.cursor || view.unscored;

  return (
    <>
      {data.items.length === 0 ? (
        <p
          className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
          data-testid="matches-empty"
        >
          {t("jobs.matching.empty")}
        </p>
      ) : (
        <div className="bg-card overflow-x-auto shadow-card rounded-xl border">
          <Table data-testid="matches-table">
            <TableHeader>
              {table.getHeaderGroups().map((group) => (
                <TableRow key={group.id}>
                  {group.headers.map((header) => (
                    <TableHead key={header.id} scope="col" className={header.column.columnDef.meta?.className}>
                      {flexRender(header.column.columnDef.header, header.getContext())}
                    </TableHead>
                  ))}
                </TableRow>
              ))}
            </TableHeader>
            <TableBody>
              {table.getRowModel().rows.map((row) => (
                <TableRow key={row.id} data-testid="matches-row" data-application-id={row.id}>
                  {row.getVisibleCells().map((cell) => (
                    <TableCell key={cell.id} className={cell.column.columnDef.meta?.className}>
                      {flexRender(cell.column.columnDef.cell, cell.getContext())}
                    </TableCell>
                  ))}
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </div>
      )}
      {data.not_scored.length > 0 ? (
        <section
          aria-labelledby="matches-not-scored-title"
          data-testid="matches-not-scored"
          className="flex flex-col gap-2"
        >
          <h2 id="matches-not-scored-title" className="font-display text-xl font-bold tracking-tight">
            {t("jobs.matching.notScored")}
          </h2>
          <p className="text-muted-foreground text-sm">{t("jobs.matching.notScoredNote")}</p>
          <ul className="bg-card divide-y shadow-card rounded-xl border">
            {data.not_scored.map((row) => (
              <li
                key={row.application_id}
                className="flex flex-wrap items-center justify-between gap-2 p-3 text-sm"
                data-testid="matches-not-scored-row"
                data-application-id={row.application_id}
              >
                <CandidateLink candidate={row.candidate} job={job} application={row.application_id} />
                <span className="text-muted-foreground">{stageOf(row.stage_id)}</span>
                <span data-testid={`matches-reason-${row.application_id}`} data-reason={row.reason}>
                  {t(`jobs.matching.reasons.${row.reason}`)}
                </span>
              </li>
            ))}
          </ul>
        </section>
      ) : null}
      {paged || data.next_cursor || data.not_scored_next_cursor ? (
        <nav aria-label={t("jobs.matching.pages.label")} className="flex flex-wrap gap-2">
          {paged ? (
            <Button
              size="sm"
              variant="outline"
              onClick={() => changeView({ stage: view.stage })}
              data-testid="matches-first-page"
            >
              {t("jobs.matching.pages.first")}
            </Button>
          ) : null}
          {data.next_cursor ? (
            <Button
              size="sm"
              variant="outline"
              onClick={() => changeView({ ...view, cursor: data.next_cursor ?? undefined })}
              data-testid="matches-next-page"
            >
              {t("jobs.matching.pages.next")}
            </Button>
          ) : null}
          {data.not_scored_next_cursor ? (
            <Button
              size="sm"
              variant="outline"
              onClick={() => changeView({ ...view, unscored: data.not_scored_next_cursor ?? undefined })}
              data-testid="matches-next-not-scored"
            >
              {t("jobs.matching.pages.nextNotScored")}
            </Button>
          ) : null}
        </nav>
      ) : null}
    </>
  );
}
