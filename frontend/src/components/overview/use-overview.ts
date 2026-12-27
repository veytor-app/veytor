import { useInfiniteQuery, useQueries, useQuery } from "@tanstack/react-query";

import { hasOrgPermission, hasUnitPermission, useMe } from "@/lib/access";
import { privacyRegisterQueryOptions } from "@/lib/candidates";
import { type Job, jobsQueryOptions } from "@/lib/jobs/api";
import { myApprovalsQuery } from "@/lib/offers/api";
import { type Board, boardQuery } from "@/lib/pipeline/api";
import { scorecardRequestsQuery } from "@/lib/pipeline/scorecards";

import { combineFlow, type StageCount, stageCounts } from "./flow";

/** The Overview reads the boards of the newest open jobs only, so its load does not grow with the unit. */
export const MAX_FLOW_JOBS = 8;

export type JobFlow = { job: Job; stages: StageCount[] | undefined };

const selectCounts = (board: Board) => stageCounts(board);

/** The open jobs of a unit, newest first, and where their applications are. */
export function useJobFlow(unit: string) {
  const me = useMe();
  const readsJobs = hasUnitPermission(me, unit, "jobs.read");
  const readsApplications = hasUnitPermission(me, unit, "applications.read");
  const jobs = useQuery({ ...jobsQueryOptions(unit, "open"), enabled: readsJobs });
  const open = jobs.data?.items ?? [];
  const shown = open.slice(0, MAX_FLOW_JOBS);
  const boards = useQueries({
    queries: readsApplications ? shown.map(({ id }) => ({ ...boardQuery(unit, id, 1), select: selectCounts })) : [],
  });
  const rows: JobFlow[] = shown.map((job, index) => ({ job, stages: boards[index]?.data }));
  const failed = boards.some(({ isError }) => isError);
  return {
    readsApplications,
    isPending: readsJobs && jobs.isPending,
    error: jobs.error,
    capped: open.length > shown.length,
    rows,
    boardsPending: boards.some(({ isPending }) => isPending),
    boardsFailed: failed,
    flow: combineFlow(rows.flatMap(({ stages }) => (stages ? [stages] : []))),
    retry: () => {
      if (jobs.isError) void jobs.refetch();
      for (const board of boards) if (board.isError) void board.refetch();
    },
  };
}

export type AttentionKey = "scorecards" | "offers" | "jobs" | "privacyOverdue" | "privacy";
export type AttentionItem = { key: AttentionKey; count: number; more: boolean };

const CLOSED_PRIVACY_STATUSES = new Set(["completed", "rejected"]);

/** What waits for the signed-in user, only from the lists their permissions open. */
export function useAttention(unit: string) {
  const me = useMe();
  const may = {
    scorecards: hasUnitPermission(me, unit, "interviews.feedback.write"),
    offers: Object.keys(me?.permissions.business_units ?? {}).some((id) => hasUnitPermission(me, id, "offers.approve")),
    jobs: hasUnitPermission(me, unit, "jobs.approve") && hasUnitPermission(me, unit, "jobs.read"),
    privacy: hasOrgPermission(me, "privacy.read"),
  };
  const scorecards = useQuery({ ...scorecardRequestsQuery(unit, "requested"), enabled: may.scorecards });
  const offers = useInfiniteQuery({ ...myApprovalsQuery(me?.user?.id ?? ""), enabled: may.offers });
  const jobs = useQuery({ ...jobsQueryOptions(unit, "pending_approval"), enabled: may.jobs });
  const privacy = useQuery({ ...privacyRegisterQueryOptions(), enabled: may.privacy });

  const requests = privacy.data?.items.filter(({ status }) => !CLOSED_PRIVACY_STATUSES.has(status)) ?? [];
  // A scheduled erasure runs by itself, so it waits for nobody unless it is late.
  const waiting = requests.filter(({ status, overdue }) => status !== "scheduled" && !overdue).length;
  const overdue = requests.filter((request) => request.overdue).length;
  const items: AttentionItem[] = [
    { key: "privacyOverdue", count: overdue, more: false },
    {
      key: "scorecards",
      count: scorecards.data?.items.length ?? 0,
      more: scorecards.data?.next_cursor != null,
    },
    {
      key: "offers",
      count: offers.data?.pages.reduce((total, page) => total + page.items.length, 0) ?? 0,
      more: offers.hasNextPage,
    },
    { key: "jobs", count: jobs.data?.items.length ?? 0, more: false },
    { key: "privacy", count: waiting, more: false },
  ];
  // A disabled query stays pending without fetching: only one that reads holds the list back.
  const queries = [scorecards, offers, jobs, privacy];
  return {
    items: items.filter(({ count }) => count > 0),
    isPending: queries.some(({ isLoading }) => isLoading),
    isError: queries.some(({ isError }) => isError),
    retry: () => {
      for (const query of queries) if (query.isError) void query.refetch();
    },
  };
}
