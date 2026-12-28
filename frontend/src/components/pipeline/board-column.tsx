import { type KeyboardEvent, useEffect, useRef, useState } from "react";

import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { defaultRangeExtractor, useVirtualizer } from "@tanstack/react-virtual";

import { useDraggable, useDroppable } from "@dnd-kit/core";
import { ArrowRightLeft, GripVertical, TriangleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { CardFit } from "@/components/matching/card-fit";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { loadVisiblePage } from "@/lib/background-reads";
import { type BoardFilters, type Card, type Column, columnQuery, type Stage } from "@/lib/pipeline/api";
import { cn } from "@/lib/utils";

import { cardName, stageName } from "./labels";
import { RediscoveredBadge } from "./rediscovered-badge";

export type CardPlacement = { card: Card; stage: string; enteredAt: string };
export type ColumnSnapshot = { pages: Pick<Column, "items" | "next_cursor">[]; count: number };
const CARD_HEIGHT = 164;

export function BoardColumn({
  unit,
  job,
  column,
  tone,
  filters,
  stages,
  placements,
  snapshot,
  setHeading,
  selected,
  canMove,
  busy,
  toggle,
  move,
  focusStage,
  inspect,
}: {
  unit: string;
  job: string;
  column: Column;
  /** The stage's colour, from `stageTones`. */
  tone: string;
  filters: BoardFilters;
  stages: Stage[];
  placements: ReadonlyMap<string, CardPlacement>;
  snapshot: ColumnSnapshot | undefined;
  setHeading: (node: HTMLHeadingElement | null) => void;
  selected: ReadonlyMap<string, Card>;
  canMove: boolean;
  busy: boolean;
  toggle: (card: Card, checked: boolean) => void;
  move: (card: Card, to: string) => void;
  focusStage: (stage: string) => void;
  inspect: (id: string) => void;
}) {
  const { t, i18n } = useTranslation();
  const stage = column.stage.id;
  const scrollRef = useRef<HTMLDivElement>(null);
  const sentinelRef = useRef<HTMLDivElement>(null);
  const focusRequest = useRef<{ index: number; handle: boolean } | null>(null);
  const [focused, setFocused] = useState<string | null>(null);
  const { setNodeRef, isOver } = useDroppable({ id: stage, disabled: !canMove || busy });
  const client = useQueryClient();
  const query = useInfiniteQuery(columnQuery(unit, job, column, filters));
  const cards = new Map<string, Card>();
  for (const page of snapshot?.pages ?? query.data.pages) {
    for (const card of page.items) {
      if (!placements.has(card.id)) cards.set(card.id, card);
    }
  }
  for (const { card, stage: destination, enteredAt } of placements.values()) {
    if (destination === stage) {
      cards.set(card.id, { ...card, stage_id: destination, stage_entered_at: enteredAt });
    }
  }
  const items = [...cards.values()];
  const shown = (value: number) => new Intl.NumberFormat(i18n.language).format(Math.max(0, value));
  const total = snapshot?.count ?? column.application_count;
  const matched = Object.keys(filters).length > 0 ? column.matched_count : undefined;
  const focusedIndex = focused ? items.findIndex((item) => item.id === focused) : -1;
  const virtual = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => CARD_HEIGHT,
    getItemKey: (index) => items[index]?.id ?? index,
    overscan: 5,
    rangeExtractor: (range) => {
      const visible = defaultRangeExtractor(range);
      const pinned = [focusedIndex, focusRequest.current?.index ?? -1].filter(
        (index) => index >= 0 && index < items.length,
      );
      return [...new Set([...visible.slice(0, 40 - pinned.length), ...pinned])].sort((a, b) => a - b);
    },
  });

  const { fetchNextPage, isFetching } = query;
  const hasNextPage = !snapshot && query.hasNextPage;
  const isFetchNextPageError = !snapshot && query.isFetchNextPageError;
  useEffect(() => {
    const root = scrollRef.current;
    const sentinel = sentinelRef.current;
    if (!root || !sentinel || !hasNextPage || isFetching || isFetchNextPageError || busy) return;
    let observer: IntersectionObserver | undefined;
    const resize = new ResizeObserver(() => {
      observer?.disconnect();
      observer = new IntersectionObserver(
        (entries) => {
          // One report can hold several changes, oldest first: only the newest is current.
          if (entries.at(-1)?.isIntersecting) loadVisiblePage(client, columnQuery(unit, job, column, filters).queryKey);
        },
        { root, rootMargin: `0px 0px ${root.clientHeight * 2}px 0px` },
      );
      observer.observe(sentinel);
    });
    resize.observe(root);
    return () => {
      resize.disconnect();
      observer?.disconnect();
    };
  }, [client, unit, job, column, filters, hasNextPage, isFetching, isFetchNextPageError, busy]);

  // Rows have a fixed height. A single scroll update avoids deferred virtualizer
  // corrections pulling the viewport back after the recruiter starts scrolling.
  function scrollToCard(index: number) {
    const scroll = scrollRef.current;
    if (!scroll) return;
    const top = index * CARD_HEIGHT;
    const bottom = top + CARD_HEIGHT;
    if (top < scroll.scrollTop) scroll.scrollTop = top;
    else if (bottom > scroll.scrollTop + scroll.clientHeight) scroll.scrollTop = bottom - scroll.clientHeight;
  }

  function focusCard() {
    const request = focusRequest.current;
    if (!request) return;
    const item = items[request.index];
    if (!item) {
      if (!hasNextPage || isFetchNextPageError) focusRequest.current = null;
      return;
    }
    const control = scrollRef.current?.querySelector<HTMLButtonElement>(
      `[data-testid="${request.handle ? "drag" : "application-open"}-${item.id}"]`,
    );
    if (control) {
      focusRequest.current = null;
      scrollToCard(request.index);
      control.focus({ preventScroll: true });
    }
  }

  useEffect(focusCard);

  function moveFocus(event: KeyboardEvent, index: number, handle: boolean) {
    if (event.defaultPrevented || (event.key !== "ArrowDown" && event.key !== "ArrowUp")) return;
    const next = index + (event.key === "ArrowDown" ? 1 : -1);
    if (next < 0 || (next >= items.length && !hasNextPage)) return;
    event.preventDefault();
    focusRequest.current = { index: next, handle };
    if (next >= items.length) {
      if (!isFetching) void fetchNextPage({ cancelRefetch: false });
    } else {
      scrollToCard(next);
      focusCard();
    }
  }

  return (
    <section
      ref={setNodeRef}
      aria-label={stageName(t, column.stage)}
      data-testid={`pipeline-column-${stage}`}
      className={cn(
        "bg-muted/70 flex w-80 max-w-[84vw] shrink-0 flex-col rounded-2xl border border-transparent transition-colors",
        isOver && "border-ring bg-muted",
      )}
    >
      <div className="flex items-center gap-2.5 px-5 pt-5 pb-3">
        <span aria-hidden="true" className="h-5 w-1.5 shrink-0 rounded-full" style={{ background: tone }} />
        <h2
          ref={setHeading}
          tabIndex={-1}
          data-testid={`pipeline-column-heading-${stage}`}
          className="font-display focus-visible:outline-ring min-w-0 flex-1 truncate rounded-md text-lg font-bold tracking-tight focus-visible:outline-2 focus-visible:outline-offset-4"
          title={stageName(t, column.stage)}
        >
          {stageName(t, column.stage)}
        </h2>
        <span
          data-testid={`pipeline-count-${stage}`}
          className="bg-card text-foreground rounded-full px-2.5 py-1 text-xs font-bold tabular-nums"
        >
          {matched === undefined
            ? shown(total)
            : t("pipeline.search.matched", { matched: shown(matched), total: shown(total) })}
        </span>
      </div>
      {/* Recycled rows and pinned focus must not become native scroll anchors. */}
      <div
        ref={scrollRef}
        className="h-[clamp(20.5rem,calc(100dvh-24rem),54rem)] overflow-y-auto overscroll-y-contain [overflow-anchor:none]"
        data-testid={`pipeline-scroll-${stage}`}
      >
        {items.length === 0 && (
          <p
            data-testid={matched === undefined ? `pipeline-empty-${stage}` : `pipeline-no-match-${stage}`}
            className="text-muted-foreground px-3 py-4 text-sm"
          >
            {matched === undefined ? t("pipeline.emptyStage") : t("pipeline.search.noMatch")}
          </p>
        )}
        <div className="relative" style={{ height: virtual.getTotalSize() }}>
          {virtual.getVirtualItems().map((row) => {
            const card = items[row.index];
            if (!card) return null;
            return (
              // biome-ignore lint/a11y/noStaticElementInteractions: track descendant focus to keep its virtual row mounted.
              <div
                key={row.key}
                className="absolute inset-x-2.5 py-1.5"
                style={{ top: row.start, height: row.size }}
                onFocus={() => setFocused(card.id)}
                onBlur={(event) => {
                  if (!event.currentTarget.contains(event.relatedTarget)) setFocused(null);
                }}
              >
                <ApplicationCard
                  card={card}
                  stages={stages}
                  chosen={selected.has(card.id)}
                  canMove={canMove}
                  busy={busy}
                  toggle={toggle}
                  move={move}
                  focusStage={focusStage}
                  inspect={inspect}
                  moveFocus={(event, handle) => moveFocus(event, row.index, handle)}
                />
              </div>
            );
          })}
          <div ref={sentinelRef} className="pointer-events-none absolute inset-x-0 bottom-0 h-px" aria-hidden />
        </div>
        {!snapshot && query.isFetchingNextPage && (
          <p role="status" className="text-muted-foreground px-3 text-sm">
            {t("pipeline.loading")}
          </p>
        )}
        {isFetchNextPageError && (
          <Button
            variant="outline"
            size="sm"
            className="m-2"
            data-testid={`pipeline-page-retry-${stage}`}
            onClick={() => void fetchNextPage()}
          >
            {t("pipeline.retry")}
          </Button>
        )}
      </div>
    </section>
  );
}

function ApplicationCard({
  card,
  stages,
  chosen,
  canMove,
  busy,
  toggle,
  move,
  focusStage,
  inspect,
  moveFocus,
}: {
  card: Card;
  stages: Stage[];
  chosen: boolean;
  canMove: boolean;
  busy: boolean;
  toggle: (card: Card, checked: boolean) => void;
  move: (card: Card, to: string) => void;
  focusStage: (stage: string) => void;
  inspect: (id: string) => void;
  moveFocus: (event: KeyboardEvent, handle: boolean) => void;
}) {
  const { t, i18n } = useTranslation();
  const name = cardName(t, card);
  const { attributes, listeners, setActivatorNodeRef, setNodeRef, isDragging } = useDraggable({
    id: card.id,
    data: { card },
    disabled: !canMove || busy,
  });
  const date = Date.parse(card.stage_entered_at);
  const hours = Math.max(0, Math.floor((Date.now() - date) / 3_600_000));
  const relative = new Intl.RelativeTimeFormat(i18n.language, { numeric: "always" });
  const movedTo = useRef<string | null>(null);
  return (
    <article
      ref={setNodeRef}
      data-testid={`pipeline-card-${card.id}`}
      className={cn(
        "bg-card shadow-card hover:border-input flex h-full flex-col justify-between rounded-xl border px-4 py-3 transition-[border-color,box-shadow]",
        (chosen || isDragging) && "border-ring ring-ring/20 ring-2",
        // The badge is a fourth line in the same fixed height.
        card.source === "talent_rediscovery" && "py-2",
      )}
    >
      <div className="flex min-w-0 items-center gap-3">
        {canMove && (
          <Checkbox
            checked={chosen}
            disabled={busy}
            onCheckedChange={(checked) => toggle(card, checked === true)}
            aria-label={t("pipeline.selectCandidate", { name })}
            data-testid={`pipeline-select-${card.id}`}
          />
        )}
        <PersonAvatar id={card.candidate.id} name={card.candidate.full_name} />
        <button
          type="button"
          className="min-w-0 flex-1 truncate text-start text-base font-semibold hover:underline"
          data-testid={`application-open-${card.id}`}
          title={name}
          onClick={() => inspect(card.id)}
          onKeyDown={(event) => moveFocus(event, false)}
        >
          <bdi {...USER_CONTENT}>{name}</bdi>
        </button>
        {card.authenticity_warning && (
          <span
            role="img"
            aria-label={t("pipeline.authenticityWarning")}
            title={t("pipeline.authenticityWarning")}
            className="text-warning shrink-0"
            data-testid={`pipeline-warning-${card.id}`}
          >
            <TriangleAlert size={16} strokeWidth={1.75} aria-hidden />
          </span>
        )}
        {canMove && (
          <Button
            type="button"
            ref={setActivatorNodeRef}
            variant="ghost"
            size="icon-sm"
            className="text-muted-foreground -me-2 cursor-grab touch-none"
            {...attributes}
            {...listeners}
            aria-label={t("pipeline.dragCandidate", { name })}
            data-testid={`drag-${card.id}`}
            onKeyDown={(event) => {
              listeners?.onKeyDown?.(event);
              if (!isDragging) moveFocus(event, true);
            }}
          >
            <GripVertical size={16} strokeWidth={1.75} aria-hidden />
          </Button>
        )}
      </div>
      <CardFit fit={card.fit} id={card.id} onReasonKeyDown={(event) => moveFocus(event, false)} />
      {card.source === "talent_rediscovery" && (
        <div>
          <RediscoveredBadge testId={`pipeline-rediscovered-${card.id}`} />
        </div>
      )}
      <div className="flex items-center justify-between gap-1">
        <time dateTime={card.stage_entered_at} className="text-muted-foreground text-sm tabular-nums">
          {hours === 0
            ? t("pipeline.underAnHour")
            : relative.format(hours >= 24 ? -Math.floor(hours / 24) : -hours, hours >= 24 ? "day" : "hour")}
        </time>
        {canMove && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="icon-xs"
                disabled={busy}
                aria-label={t("pipeline.moveTo")}
                data-testid={`pipeline-move-${card.id}`}
              >
                <ArrowRightLeft size={16} strokeWidth={1.75} aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent
              align="end"
              onCloseAutoFocus={(event) => {
                // The card leaves this column with its menu button, so focus goes to where it went.
                if (!movedTo.current) return;
                event.preventDefault();
                focusStage(movedTo.current);
                movedTo.current = null;
              }}
            >
              {stages
                .filter((stage) => stage.id !== card.stage_id)
                .map((stage) => (
                  <DropdownMenuItem
                    key={stage.id}
                    data-testid={`pipeline-move-${card.id}-${stage.id}`}
                    onSelect={() => {
                      movedTo.current = stage.id;
                      move(card, stage.id);
                    }}
                  >
                    {stageName(t, stage)}
                  </DropdownMenuItem>
                ))}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </div>
    </article>
  );
}
