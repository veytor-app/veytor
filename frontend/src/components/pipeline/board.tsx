import { useEffect, useRef, useState } from "react";

import { type InfiniteData, keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import {
  type CollisionDetection,
  DndContext,
  DragOverlay,
  type KeyboardCoordinateGetter,
  PointerSensor,
  pointerWithin,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import { Plus, SlidersHorizontal } from "lucide-react";
import { useTranslation } from "react-i18next";

import { JobStatusBadge } from "@/components/jobs/job-status-badge";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { SpamBanner } from "@/components/spam/spam-banner";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { hasUnitPermission, useMe } from "@/lib/access";
import { type MeBusinessUnit, useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import {
  type BoardFilters,
  boardQuery,
  type Card,
  type Column,
  columnQuery,
  type Move,
  moveApplications,
  pipelineKey,
} from "@/lib/pipeline/api";
import { hasRequestFilters, type PipelineView, requestFilters } from "@/lib/pipeline/filters";
import { type LiveState, useBoardLive } from "@/lib/pipeline/live";
import { stageTones } from "@/lib/pipeline/stage-tone";
import { bindToIdentity } from "@/lib/session";

import { ApplicationSheet } from "./application-sheet";
import { BoardColumn, type CardPlacement, type ColumnSnapshot } from "./board-column";
import { BoardFilters as FilterBar } from "./board-filters";
import { AddCandidateDialog } from "./intake";
import { IntakeDrops } from "./intake-drops";
import { PipelineKeyboardSensor } from "./keyboard-sensor";
import { cardName, moveError, pipelineError, searchProblem, stageName } from "./labels";
import { RediscoveryColumn } from "./rediscovery-column";

type BoardProps = {
  job: string;
  applicationId: string | undefined;
  view: PipelineView;
  showApplication: (id?: string) => void;
  changeView: (view: PipelineView) => void;
};
const NO_FILTERS: BoardFilters = {};
const EMPTY_PLACEMENTS: ReadonlyMap<string, CardPlacement> = new Map();
const KEYBOARD_DROP_CODES = ["Space", "Enter"];
type BoardMove = Move & { keyboardCard?: Card };
type Projection = { columns: Map<string, ColumnSnapshot>; cards: Map<string, CardPlacement> };

function projectMove(before: ReadonlyMap<string, ColumnSnapshot>, cards: Map<string, CardPlacement>): Projection {
  const columns = new Map<string, ColumnSnapshot>();
  function adjust(stage: string, delta: number) {
    const column = columns.get(stage) ?? before.get(stage);
    if (column) columns.set(stage, { ...column, count: column.count + delta });
  }
  for (const { card, stage } of cards.values()) {
    adjust(card.stage_id, -1);
    adjust(stage, 1);
  }
  return { columns, cards };
}

function sameFirstPage(column: Column, page: ColumnSnapshot["pages"][number]) {
  return (
    page.next_cursor === column.next_cursor &&
    page.items.length === column.items.length &&
    page.items.every((card, index) => {
      const boardCard = column.items[index];
      return card.id === boardCard?.id && card.stage_entered_at === boardCard.stage_entered_at;
    })
  );
}

/** The board's stream state: live, or not live (delayed or reconnecting) while it polls instead. */
function LiveStatus({ state }: { state: LiveState }) {
  const { t } = useTranslation();
  const live = state === "live";
  return (
    <p
      role="status"
      data-testid="pipeline-live-status"
      data-live={live ? "true" : "false"}
      className="text-muted-foreground inline-flex items-center gap-1.5 text-xs"
    >
      <span
        aria-hidden="true"
        className={live ? "bg-muted-foreground size-1.5 rounded-full" : "bg-warning size-1.5 rounded-full"}
      />
      {live ? t("pipeline.live.live") : t("pipeline.live.notLive")}
    </p>
  );
}

export function PipelineBoardPage(props: BoardProps) {
  const { unit } = useActiveBusinessUnit();
  return unit ? <UnitBoard key={`${unit.id}:${props.job}`} unit={unit} {...props} /> : null;
}

function UnitBoard({
  unit: businessUnit,
  job,
  applicationId,
  view,
  showApplication,
  changeView,
}: BoardProps & { unit: MeBusinessUnit }) {
  const unit = businessUnit.id;
  const { t } = useTranslation();
  const me = useMe();
  const canMove = hasUnitPermission(me, unit, "applications.manage");
  const canCreate = hasUnitPermission(me, unit, "candidates.manage");
  const canConfigure = hasUnitPermission(me, unit, "jobs.manage");
  const canRediscover = hasUnitPermission(me, unit, "candidates.pii.read");
  const [searchBlocked, setSearchBlocked] = useState(false);
  const effectiveView = searchBlocked ? { ...view, q: undefined } : view;
  // The time presets resolve against the moment they were chosen, so a refetch asks the same question.
  const clock = useRef({ entered: view.entered, at: Date.now() });
  if (clock.current.entered !== view.entered) clock.current = { entered: view.entered, at: Date.now() };
  const enteredAt = clock.current.at;
  const filters = requestFilters(effectiveView, enteredAt);
  const filtered = hasRequestFilters(filters);
  const filteredBoard = useQuery({ ...boardQuery(unit, job, 50, filters), placeholderData: keepPreviousData });
  // A one-column scope filters that column only; the others keep their unfiltered view.
  const scoped = Boolean(view.stage) && filtered;
  const plainBoard = useQuery({ ...boardQuery(unit, job), enabled: scoped, placeholderData: keepPreviousData });
  const scopedColumn = filteredBoard.data?.stages.find(({ stage }) => stage.id === view.stage);
  const boardData =
    scoped && scopedColumn && plainBoard.data
      ? {
          ...plainBoard.data,
          // Neither opaque cursor covers both snapshots. Request an initial resync.
          events_position: "",
          stages: plainBoard.data.stages.map((column) => (column.stage.id === view.stage ? scopedColumn : column)),
        }
      : scoped
        ? undefined
        : filteredBoard.data;
  const board = scoped && !filteredBoard.isError && plainBoard.isError ? plainBoard : filteredBoard;
  // A board kept from the previous filters shows the page chrome only: its cards would seed the new columns.
  const outdated = filteredBoard.isPlaceholderData || (scoped && plainBoard.isPlaceholderData);
  const problem = searchProblem(filteredBoard.error);
  // biome-ignore lint/correctness/useExhaustiveDependencies: only a new answer of the API hides the field.
  useEffect(() => {
    if (problem !== "unavailable") return;
    setSearchBlocked(true);
    changeView({ ...view, q: undefined });
  }, [problem]);
  const filtersOf = (stage: string): BoardFilters => (scoped && stage !== view.stage ? NO_FILTERS : filters);
  const client = useQueryClient();
  const [active, setActive] = useState<Card>();
  const [adding, setAdding] = useState(false);
  const [selected, setSelected] = useState<Map<string, Card>>(new Map());
  const [notice, setNotice] = useState<{ error: unknown; names: string[]; bulk: boolean }>();
  // Set by a move refused for an erased candidate, until a read of the board shows which one it was.
  const dropErased = useRef(false);
  const [projection, setProjection] = useState<Projection>();
  const [refreshFailed, setRefreshFailed] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const stageHeadings = useRef(new Map<string, HTMLHeadingElement>());
  const keyboardTarget = useRef<string | null>(null);
  const dragCard = useRef<Card | null>(null);
  const inspectTrigger = useRef<HTMLElement | null>(null);
  const bulkMovedTo = useRef<string | null>(null);
  const heading = useRef<HTMLDivElement>(null);
  const columns = boardData?.stages ?? [];
  const stages = columns.map(({ stage }) => stage);
  const tones = stageTones(stages);
  const nameOfStage = (id: string) =>
    stageName(
      t,
      stages.find((stage) => stage.id === id),
    );
  function focusStage(stage: string) {
    const target = stageHeadings.current.get(stage) ?? heading.current;
    target?.focus();
  }

  async function refreshBoard(identity: ReturnType<typeof bindToIdentity>) {
    await identity(async () => {
      setRefreshing(true);
      setRefreshFailed(false);
      const boardOptions = [boardQuery(unit, job, 50, filters), ...(scoped ? [boardQuery(unit, job)] : [])];
      const columnPrefix = [...pipelineKey(unit), "column", job];
      const boardFilter = { queryKey: [...pipelineKey(unit), "board", job] };
      const columnFilter = { queryKey: columnPrefix, type: "active" } as const;
      try {
        // A read started before the POST cannot confirm the result of the write.
        await Promise.all([client.cancelQueries(boardFilter), client.cancelQueries(columnFilter)]);
        const reads = identity(() =>
          Promise.all([
            Promise.all(boardOptions.map((options) => client.fetchQuery({ ...options, staleTime: 0 }))),
            client.refetchQueries(columnFilter, { throwOnError: true }),
          ]),
        );
        if (!reads) return;
        const [[freshFiltered, freshPlain]] = await reads;
        identity(() => {
          const fresh = {
            stages: (freshPlain ?? freshFiltered)?.stages.map((column) =>
              scoped && column.stage.id === view.stage
                ? (freshFiltered?.stages.find(({ stage }) => stage.id === column.stage.id) ?? column)
                : column,
            ),
          };
          const agree = (fresh.stages ?? []).every((column) => {
            const options = columnQuery(unit, job, column, filtersOf(column.stage.id));
            const firstPage = client.getQueryData(options.queryKey)?.pages[0];
            return !firstPage || sameFirstPage(column, firstPage);
          });
          if (agree) {
            setProjection(undefined);
            if (dropErased.current) {
              dropErased.current = false;
              keepReadCards();
            }
          } else setRefreshFailed(true);
          void client.invalidateQueries({
            queryKey: pipelineKey(unit),
            predicate: ({ queryKey }) => queryKey[2] === "application" || queryKey[2] === "candidate",
          });
        });
      } catch {
        identity(() => setRefreshFailed(true));
      } finally {
        identity(() => setRefreshing(false));
      }
    });
  }

  /** Keeps selected only the cards that the last read shows and whose candidate is not erased. */
  function keepReadCards() {
    const read = new Map(
      client
        .getQueryCache()
        .findAll({ queryKey: [...pipelineKey(unit), "column", job], type: "active" })
        .flatMap(({ state }) => (state.data as InfiniteData<ColumnSnapshot["pages"][number]> | undefined)?.pages ?? [])
        .flatMap((page) => page.items)
        .map((card) => [card.id, card]),
    );
    setSelected((previous) => {
      const next = new Map<string, Card>();
      for (const id of previous.keys()) {
        const card = read.get(id);
        if (card && !card.candidate.anonymized) next.set(id, card);
      }
      return next;
    });
  }

  const mutation = useMutation({
    mutationFn: (move: BoardMove) => moveApplications(unit, job, move),
    onMutate: (move) => {
      const identity = bindToIdentity();
      // Hold cards and counts from the same pre-write view until the refresh can replace both.
      const before = new Map<string, ColumnSnapshot>();
      for (const column of columns) {
        const pages = client.getQueryData(columnQuery(unit, job, column, filtersOf(column.stage.id)).queryKey)?.pages;
        const firstPage = pages?.[0];
        before.set(column.stage.id, {
          pages: firstPage && sameFirstPage(column, firstPage) ? pages : [column],
          count: column.application_count,
        });
      }
      const enteredAt = new Date().toISOString();
      setNotice(undefined);
      if (move.keyboardCard) focusStage(move.target);
      setProjection(
        projectMove(before, new Map(move.cards.map((card) => [card.id, { card, stage: move.target, enteredAt }]))),
      );
      return { identity, before };
    },
    onSuccess: (moved, move, context) => {
      context.identity(() => {
        const before = new Map(move.cards.map((card) => [card.id, card]));
        const placements = new Map<string, CardPlacement>();
        for (const card of moved) {
          const original = before.get(card.id);
          if (original)
            placements.set(card.id, { card: original, stage: card.stage_id, enteredAt: card.stage_entered_at });
        }
        setProjection(projectMove(context.before, placements));
        setSelected((previous) => {
          const remaining = new Map(previous);
          for (const card of moved) remaining.delete(card.id);
          return remaining;
        });
      });
    },
    onError: (error, { cards, target, bulk, keyboardCard }, context) => {
      context?.identity(() => {
        const conflict = isApiError(error) ? error.pipelineConflict : undefined;
        const stale = new Map(conflict?.items?.map((item) => [item.application_id, item.current_stage_id]));
        if (conflict?.current_stage_id && cards[0]) stale.set(cards[0].id, conflict.current_stage_id);
        const replacements = new Map<string, CardPlacement>();
        for (const card of cards) {
          const stage = stale.get(card.id);
          if (stage) replacements.set(card.id, { card, stage, enteredAt: card.stage_entered_at });
        }
        setProjection(replacements.size ? projectMove(context.before, replacements) : undefined);
        setNotice({ error, bulk, names: cards.filter((card) => stale.has(card.id)).map((card) => cardName(t, card)) });
        // After a lost answer the selected cards may already be elsewhere.
        if (stale.size || isWriteOutcomeUnknown(error)) setSelected(new Map());
        dropErased.current = isApiError(error) && error.type === "urn:talvoro:problem:candidate-anonymized";
        if (keyboardCard && document.activeElement === stageHeadings.current.get(target)) {
          focusStage(stale.get(keyboardCard.id) ?? keyboardCard.stage_id);
        }
      });
    },
    onSettled: (_data, _error, _move, context) => {
      if (context) return refreshBoard(context.identity);
    },
  });
  const busy = mutation.isPending || refreshing || refreshFailed;
  // The board's live stream (spec §7.10): events apply after a drag ends, never in the middle of it.
  const live = useBoardLive({
    unit,
    job,
    position: boardData?.events_position,
    hold: () => dragCard.current !== null,
  });

  const keyboardCoordinates: KeyboardCoordinateGetter = (event, { context }) => {
    if (event.code !== "ArrowLeft" && event.code !== "ArrowRight") return;
    event.preventDefault();
    const from = keyboardTarget.current ?? dragCard.current?.stage_id;
    const index = stages.findIndex(({ id }) => id === from);
    const target = stages[index + (event.code === "ArrowRight" ? 1 : -1)];
    if (!target || !context.collisionRect) return;
    const node = context.droppableContainers.get(target.id)?.node.current;
    if (!node) return;
    keyboardTarget.current = target.id;
    node.scrollIntoView({ block: "nearest", inline: "nearest" });
    const rect = node.getBoundingClientRect();
    return { x: rect.left + (rect.width - context.collisionRect.width) / 2, y: rect.top + 55 };
  };
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
    useSensor(PipelineKeyboardSensor, {
      coordinateGetter: keyboardCoordinates,
      keyboardCodes: { start: KEYBOARD_DROP_CODES, end: KEYBOARD_DROP_CODES, cancel: ["Escape", "Tab"] },
    }),
  );
  const detect: CollisionDetection = (args) => {
    if (keyboardTarget.current) return [{ id: keyboardTarget.current }];
    return pointerWithin(args);
  };

  if (board.isPending || (scoped && !boardData && !board.isError))
    return <QueryLoading testId="pipeline-loading" label={t("pipeline.loading")} />;
  if (problem === "unavailable") return <QueryLoading testId="pipeline-loading" label={t("pipeline.loading")} />;
  if (problem === "too_short") {
    return (
      <QueryError
        error={board.error}
        testId="pipeline-error"
        message={t("pipeline.search.tooShort")}
        retryLabel={t("pipeline.filters.clearAll")}
        onRetry={() => changeView({})}
      />
    );
  }
  if (live.denied === 404) return <NotFoundContent />;
  if (live.denied === 403) return <ForbiddenContent />;
  if (
    board.isError &&
    (!boardData || live.state === "ended" || (isApiError(board.error) && [401, 403, 404].includes(board.error.status)))
  ) {
    if (isApiError(board.error) && board.error.status === 404) return <NotFoundContent />;
    if (isApiError(board.error) && board.error.status === 403) return <ForbiddenContent />;
    return (
      <QueryError
        error={board.error}
        testId="pipeline-error"
        message={pipelineError(t, board.error)}
        retryLabel={t("pipeline.retry")}
        onRetry={() => void board.refetch()}
      />
    );
  }
  if (!boardData) return null;

  function moveCards(cards: Card[], target: string, bulk: boolean, keyboardCard?: Card) {
    if (!canMove || busy || !cards.length || cards.some((card) => card.stage_id === target)) return;
    mutation.mutate({ cards, target, bulk, ...(keyboardCard ? { keyboardCard } : {}) });
  }

  function inspect(id: string) {
    inspectTrigger.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    showApplication(id);
  }

  return (
    <div data-testid="pipeline-board" className="min-w-0">
      <div ref={heading} tabIndex={-1}>
        <PageHeader
          title={<bdi {...USER_CONTENT}>{boardData.job.title}</bdi>}
          compact
          meta={
            <>
              <JobStatusBadge status={boardData.job.status} testId="pipeline-job-status" />
              <LiveStatus state={live.state} />
            </>
          }
          actions={
            <>
              <Button asChild variant="ghost" size="sm">
                <Link to="/pipeline" data-testid="pipeline-index-link">
                  {t("pipeline.allJobs")}
                </Link>
              </Button>
              {canConfigure && (
                <Button asChild variant="outline" size="sm">
                  <Link
                    to="/jobs/$jobId/pipeline/settings"
                    params={{ jobId: job }}
                    data-testid="pipeline-stage-settings"
                  >
                    <SlidersHorizontal size={16} strokeWidth={1.75} aria-hidden />
                    {t("pipeline.settings.title")}
                  </Link>
                </Button>
              )}
              {canMove && boardData.job.status === "open" && (
                <Button size="sm" data-testid="pipeline-add-candidate" onClick={() => setAdding(true)}>
                  <Plus size={16} strokeWidth={1.75} aria-hidden />
                  {t("pipeline.intake.addCandidate")}
                </Button>
              )}
            </>
          }
        />
      </div>
      <IntakeDrops unit={unit} job={job} />
      {canMove && <SpamBanner unit={unit} job={job} />}
      {/* Always in the DOM, so screen readers announce the message when it appears. */}
      <div role="status">
        {searchBlocked ? (
          <p className="bg-warning-subtle mb-4 rounded-md border p-3 text-sm" data-testid="pipeline-search-unavailable">
            {t(filtered ? "pipeline.search.unavailableFiltered" : "pipeline.search.unavailable")}
          </p>
        ) : null}
      </div>
      <FilterBar view={effectiveView} stages={stages} canSearch={!searchBlocked} change={(next) => changeView(next)} />
      {selected.size > 0 && canMove && (
        <div className="bg-card mb-3 flex flex-wrap items-center gap-2 shadow-card rounded-xl border p-2">
          <span className="text-sm" role="status">
            {t("pipeline.selected", { count: selected.size })}
          </span>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm" disabled={busy} data-testid="pipeline-bulk-move">
                {t("pipeline.moveSelected")}
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent
              onCloseAutoFocus={(event) => {
                // The selection goes with the move, and this button with it.
                if (!bulkMovedTo.current) return;
                event.preventDefault();
                focusStage(bulkMovedTo.current);
                bulkMovedTo.current = null;
              }}
            >
              {stages.map((stage) => (
                <DropdownMenuItem
                  key={stage.id}
                  data-testid={`pipeline-bulk-to-${stage.id}`}
                  disabled={[...selected.values()].some((card) => card.stage_id === stage.id)}
                  onSelect={() => {
                    bulkMovedTo.current = stage.id;
                    moveCards([...selected.values()], stage.id, true);
                  }}
                >
                  {stageName(t, stage)}
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
          <Button
            variant="ghost"
            size="sm"
            data-testid="pipeline-clear-selection"
            onClick={() => setSelected(new Map())}
          >
            {t("pipeline.clearSelection")}
          </Button>
        </div>
      )}
      {notice && (
        <p
          role="alert"
          data-testid="pipeline-move-error"
          className="bg-card mb-3 shadow-card rounded-xl border p-3 text-sm"
        >
          {moveError(t, notice.error, notice.bulk)}
          {notice.names.length > 0 && <span> {notice.names.join(", ")}</span>}
        </p>
      )}
      {refreshFailed && (
        <div
          role="alert"
          className="bg-card mb-3 flex flex-wrap items-center gap-2 shadow-card rounded-xl border p-3 text-sm"
        >
          <p>{t("pipeline.error.refreshBoard")}</p>
          <Button
            size="sm"
            variant="outline"
            data-testid="pipeline-refresh-retry"
            onClick={() => void refreshBoard(bindToIdentity())}
          >
            {t("pipeline.retry")}
          </Button>
        </div>
      )}
      <DndContext
        id="pipeline-dnd"
        sensors={sensors}
        collisionDetection={detect}
        accessibility={{
          restoreFocus: false,
          screenReaderInstructions: { draggable: t("pipeline.dragInstructions") },
          announcements: {
            onDragStart: () => t("pipeline.pickedUp"),
            onDragOver: ({ over }) =>
              over ? t("pipeline.targetStage", { stage: nameOfStage(String(over.id)) }) : undefined,
            onDragEnd: ({ over }) =>
              over ? t("pipeline.dropped", { stage: nameOfStage(String(over.id)) }) : t("pipeline.dragCancelled"),
            onDragCancel: () => t("pipeline.dragCancelled"),
          },
        }}
        onDragStart={({ active: source }) => {
          const card = source.data.current?.card as Card | undefined;
          if (!card) return;
          dragCard.current = card;
          setActive(card);
        }}
        onDragCancel={({ activatorEvent }) => {
          if (activatorEvent instanceof KeyboardEvent && dragCard.current && document.activeElement === document.body) {
            focusStage(dragCard.current.stage_id);
          }
          keyboardTarget.current = null;
          dragCard.current = null;
          setActive(undefined);
          live.flush();
        }}
        onDragEnd={({ over, activatorEvent }) => {
          const target = keyboardTarget.current ?? over?.id;
          const card = dragCard.current;
          if (card && typeof target === "string") {
            moveCards([card], target, false, activatorEvent instanceof KeyboardEvent ? card : undefined);
          }
          keyboardTarget.current = null;
          dragCard.current = null;
          setActive(undefined);
          live.flush();
        }}
      >
        <div data-testid="pipeline-columns" className="flex gap-4 overflow-x-auto overscroll-x-contain pb-3">
          {canRediscover && (
            <RediscoveryColumn
              unit={unit}
              job={job}
              stages={stages}
              applications={columns.reduce((total, column) => total + column.application_count, 0)}
              canManage={canMove}
              added={() => void refreshBoard(bindToIdentity())}
              showApplication={showApplication}
            />
          )}
          {outdated && (
            <div className="min-w-0 flex-1">
              <QueryLoading testId="pipeline-filtering" label={t("pipeline.loading")} />
            </div>
          )}
          {(outdated ? [] : columns).map((column) => (
            <BoardColumn
              key={column.stage.id}
              unit={unit}
              job={job}
              column={column}
              tone={tones.get(column.stage.id) ?? "var(--stage-1)"}
              filters={filtersOf(column.stage.id)}
              stages={stages}
              placements={projection?.cards ?? EMPTY_PLACEMENTS}
              snapshot={projection?.columns.get(column.stage.id)}
              setHeading={(node) => {
                if (node) stageHeadings.current.set(column.stage.id, node);
                else stageHeadings.current.delete(column.stage.id);
              }}
              selected={selected}
              canMove={canMove}
              busy={busy}
              toggle={(card, checked) =>
                setSelected((previous) => {
                  const next = new Map(previous);
                  if (checked && next.size < 100) next.set(card.id, card);
                  if (!checked) next.delete(card.id);
                  return next;
                })
              }
              move={(card, target) => moveCards([card], target, false, card)}
              focusStage={focusStage}
              inspect={inspect}
            />
          ))}
        </div>
        <DragOverlay dropAnimation={null}>
          {active && (
            <div
              data-testid="pipeline-drag-overlay"
              className="border-ring bg-card truncate shadow-card rounded-xl border p-3 text-sm font-medium"
            >
              <bdi {...USER_CONTENT}>{cardName(t, active)}</bdi>
            </div>
          )}
        </DragOverlay>
      </DndContext>
      {adding && (
        <AddCandidateDialog
          unit={businessUnit}
          job={job}
          canCreate={canCreate}
          close={() => setAdding(false)}
          inspect={(id) => {
            setAdding(false);
            showApplication(id);
          }}
        />
      )}
      <ApplicationSheet
        unit={unit}
        job={job}
        applicationId={applicationId}
        close={() => showApplication(undefined)}
        restoreFocus={() => {
          const trigger = inspectTrigger.current;
          if (trigger?.isConnected) trigger.focus();
          else heading.current?.focus();
        }}
      />
    </div>
  );
}
