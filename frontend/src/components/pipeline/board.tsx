import { useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import {
  type CollisionDetection,
  DndContext,
  DragOverlay,
  type KeyboardCoordinateGetter,
  KeyboardSensor,
  PointerSensor,
  pointerWithin,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import { useTranslation } from "react-i18next";

import { JobStatusBadge } from "@/components/jobs/job-status-badge";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { ForbiddenContent } from "@/components/shell/forbidden-page";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import { boardQuery, type Card, type Move, moveApplications, pipelineKey } from "@/lib/pipeline/api";
import { bindToIdentity } from "@/lib/session";

import { ApplicationSheet } from "./application-sheet";
import { BoardColumn, type CardPlacement } from "./board-column";
import { AddCandidateDialog } from "./intake";
import { cardName, pipelineError, stageName } from "./labels";

type BoardProps = { job: string; applicationId: string | undefined; showApplication: (id?: string) => void };
const EMPTY_PLACEMENTS: ReadonlyMap<string, CardPlacement> = new Map();

export function PipelineBoardPage(props: BoardProps) {
  const { unit } = useActiveBusinessUnit();
  return unit ? <UnitBoard key={`${unit.id}:${props.job}`} unit={unit.id} {...props} /> : null;
}

function UnitBoard({ unit, job, applicationId, showApplication }: BoardProps & { unit: string }) {
  const { t } = useTranslation();
  const me = useMe();
  const canMove = hasUnitPermission(me, unit, "applications.manage");
  const canCreate = hasUnitPermission(me, unit, "candidates.manage");
  const canConfigure = hasUnitPermission(me, unit, "jobs.manage");
  const board = useQuery(boardQuery(unit, job));
  const client = useQueryClient();
  const [active, setActive] = useState<Card>();
  const [adding, setAdding] = useState(false);
  const [selected, setSelected] = useState<Map<string, Card>>(new Map());
  const [notice, setNotice] = useState<{ error: unknown; names: string[] }>();
  const [projection, setProjection] = useState<{ boardVersion: number; cards: Map<string, CardPlacement> }>();
  const keyboardTarget = useRef<string | null>(null);
  const dragCard = useRef<Card | null>(null);
  const inspectTrigger = useRef<HTMLElement | null>(null);
  const heading = useRef<HTMLDivElement>(null);
  const columns = board.data?.stages ?? [];
  const stages = columns.map(({ stage }) => stage);
  const nameOfStage = (id: string) =>
    stageName(
      t,
      stages.find((stage) => stage.id === id),
    );
  const mutation = useMutation({
    mutationFn: (move: Move) => moveApplications(unit, job, move),
    onMutate: (move) => {
      const identity = bindToIdentity();
      setNotice(undefined);
      const enteredAt = new Date().toISOString();
      setProjection({
        boardVersion: board.dataUpdatedAt,
        cards: new Map(move.cards.map((card) => [card.id, { card, stage: move.target, enteredAt }])),
      });
      return { identity, boardVersion: board.dataUpdatedAt };
    },
    onSuccess: (moved, move, context) => {
      context.identity(() => {
        const before = new Map(move.cards.map((card) => [card.id, card]));
        setProjection({
          boardVersion: context.boardVersion,
          cards: new Map(
            moved.flatMap((card) => {
              const original = before.get(card.id);
              return original
                ? [[card.id, { card: original, stage: card.stage_id, enteredAt: card.stage_entered_at }]]
                : [];
            }),
          ),
        });
        setSelected((previous) => {
          const remaining = new Map(previous);
          for (const card of moved) remaining.delete(card.id);
          return remaining;
        });
      });
    },
    onError: (error, { cards }, context) => {
      context?.identity(() => {
        const conflict = isApiError(error) ? error.pipelineConflict : undefined;
        const stale = new Map(conflict?.items?.map((item) => [item.application_id, item.current_stage_id]));
        if (conflict?.current_stage_id && cards[0]) stale.set(cards[0].id, conflict.current_stage_id);
        const replacements = new Map<string, CardPlacement>();
        for (const card of cards) {
          const stage = stale.get(card.id);
          if (stage) replacements.set(card.id, { card, stage, enteredAt: card.stage_entered_at });
        }
        setProjection({ boardVersion: context.boardVersion, cards: replacements });
        setNotice({ error, names: cards.filter((card) => stale.has(card.id)).map((card) => cardName(t, card)) });
        if (stale.size) setSelected(new Map());
      });
    },
    onSettled: async (_data, _error, _move, context) => {
      await context?.identity(() => client.invalidateQueries({ queryKey: pipelineKey(unit) }));
      context?.identity(() => setProjection(undefined));
    },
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
    useSensor(KeyboardSensor, { coordinateGetter: keyboardCoordinates, scrollBehavior: "auto" }),
  );
  const detect: CollisionDetection = (args) => {
    if (keyboardTarget.current) return [{ id: keyboardTarget.current }];
    return pointerWithin(args);
  };

  if (board.isPending) return <QueryLoading testId="pipeline-loading" label={t("pipeline.loading")} />;
  if (board.isError && !board.data) {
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
  if (!board.data) return null;

  function moveCards(cards: Card[], target: string, bulk: boolean) {
    if (!canMove || mutation.isPending || !cards.length || cards.some((card) => card.stage_id === target)) return;
    mutation.mutate({ cards, target, bulk });
  }

  function inspect(id: string) {
    inspectTrigger.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    showApplication(id);
  }

  return (
    <div data-testid="pipeline-board" className="min-w-0">
      <div ref={heading} tabIndex={-1}>
        <PageHeader
          title={<bdi {...USER_CONTENT}>{board.data.job.title}</bdi>}
          description={t("pipeline.boardDescription")}
        />
      </div>
      <div className="mb-4 flex flex-wrap items-center gap-2">
        <JobStatusBadge status={board.data.job.status} testId="pipeline-job-status" />
        <Button asChild variant="outline" size="sm">
          <Link to="/pipeline" data-testid="pipeline-index-link">
            {t("pipeline.allJobs")}
          </Link>
        </Button>
        {canConfigure && (
          <Button asChild variant="outline" size="sm">
            <Link to="/jobs/$jobId/pipeline/settings" params={{ jobId: job }} data-testid="pipeline-stage-settings">
              {t("pipeline.settings.title")}
            </Link>
          </Button>
        )}
        {canMove && board.data.job.status === "open" && (
          <Button size="sm" className="sm:ms-auto" data-testid="pipeline-add-candidate" onClick={() => setAdding(true)}>
            {t("pipeline.intake.addCandidate")}
          </Button>
        )}
      </div>
      {selected.size > 0 && canMove && (
        <div className="bg-card mb-3 flex flex-wrap items-center gap-2 rounded-md border p-2">
          <span className="text-sm" role="status">
            {t("pipeline.selected", { count: selected.size })}
          </span>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm" disabled={mutation.isPending} data-testid="pipeline-bulk-move">
                {t("pipeline.moveSelected")}
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent>
              {stages.map((stage) => (
                <DropdownMenuItem
                  key={stage.id}
                  data-testid={`pipeline-bulk-to-${stage.id}`}
                  disabled={[...selected.values()].some((card) => card.stage_id === stage.id)}
                  onSelect={() => moveCards([...selected.values()], stage.id, true)}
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
        <p role="alert" data-testid="pipeline-move-error" className="bg-card mb-3 rounded-md border p-3 text-sm">
          {pipelineError(t, notice.error)}
          {notice.names.length > 0 && <span> {notice.names.join(", ")}</span>}
        </p>
      )}
      <DndContext
        id="pipeline-dnd"
        sensors={sensors}
        collisionDetection={detect}
        accessibility={{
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
        onDragCancel={() => {
          keyboardTarget.current = null;
          dragCard.current = null;
          setActive(undefined);
        }}
        onDragEnd={({ over }) => {
          const target = keyboardTarget.current ?? over?.id;
          if (dragCard.current && typeof target === "string") moveCards([dragCard.current], target, false);
          keyboardTarget.current = null;
          dragCard.current = null;
          setActive(undefined);
        }}
      >
        <div data-testid="pipeline-columns" className="flex gap-3 overflow-x-auto overscroll-x-contain pb-3">
          {columns.map((column) => (
            <BoardColumn
              key={column.stage.id}
              unit={unit}
              job={job}
              column={column}
              stages={stages}
              placements={projection?.boardVersion === board.dataUpdatedAt ? projection.cards : EMPTY_PLACEMENTS}
              selected={selected}
              canMove={canMove}
              busy={mutation.isPending}
              toggle={(card, checked) =>
                setSelected((previous) => {
                  const next = new Map(previous);
                  if (checked && next.size < 100) next.set(card.id, card);
                  if (!checked) next.delete(card.id);
                  return next;
                })
              }
              move={(card, target) => moveCards([card], target, false)}
              inspect={inspect}
            />
          ))}
        </div>
        <DragOverlay dropAnimation={null}>
          {active && (
            <div className="border-ring bg-card truncate rounded-md border p-3 text-sm font-medium">
              <bdi {...USER_CONTENT}>{cardName(t, active)}</bdi>
            </div>
          )}
        </DragOverlay>
      </DndContext>
      {adding && (
        <AddCandidateDialog
          unit={unit}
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
