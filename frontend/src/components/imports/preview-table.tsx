import { useEffect, useRef } from "react";

import { Link } from "@tanstack/react-router";
import { useVirtualizer } from "@tanstack/react-virtual";

import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { MONO_CLASSES, USER_CONTENT } from "@/components/privacy/portal-format";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import type { ImportRow } from "@/lib/imports";

const COLUMNS = ["line", "name", "keys", "action", "matched", "reasons"] as const;
const ESTIMATED_ROW = 72;
const GRID = "grid grid-cols-[3rem_minmax(11rem,1fr)_minmax(11rem,1.3fr)_6rem_6rem_minmax(13rem,2fr)] gap-3 px-4";

type TableProps = {
  rows: readonly ImportRow[];
  hasMore: boolean;
  loadingMore: boolean;
  failedMore: boolean;
  onMore: () => void;
};

/** The preview rows of one tab, in line order. */
export function PreviewTable(props: TableProps) {
  const { t } = useTranslation();
  return (
    <ImportRowsTable
      {...props}
      label={t("imports.preview.table")}
      headers={COLUMNS.map((column) => t(`imports.preview.columns.${column}`))}
      grid={GRID}
      minWidth="min-w-[59rem]"
      renderRow={(row) => <Row row={row} />}
    />
  );
}

/** Import rows in line order. Only the rows in view are in the document. */
export function ImportRowsTable({
  rows,
  hasMore,
  loadingMore,
  failedMore,
  onMore,
  label,
  headers,
  grid,
  minWidth,
  renderRow,
}: TableProps & {
  label: string;
  headers: readonly string[];
  grid: string;
  minWidth: string;
  renderRow: (row: ImportRow) => React.ReactNode;
}) {
  const { t } = useTranslation();
  const scroller = useRef<HTMLDivElement>(null);
  const virtual = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scroller.current,
    estimateSize: () => ESTIMATED_ROW,
    getItemKey: (index) => rows[index]?.line ?? index,
    overscan: 8,
  });
  const items = virtual.getVirtualItems();
  const last = items.at(-1)?.index ?? 0;
  const nearEnd = rows.length > 0 && last >= rows.length - 20;

  useEffect(() => {
    if (nearEnd && hasMore && !loadingMore && !failedMore) onMore();
  }, [nearEnd, hasMore, loadingMore, failedMore, onMore]);

  if (rows.length === 0) {
    return (
      <p className="bg-card text-muted-foreground rounded-xl border p-4 text-sm" data-testid="import-rows-empty">
        {t("imports.preview.empty")}
      </p>
    );
  }
  return (
    <div className="bg-card shadow-card overflow-hidden rounded-xl border">
      {/* biome-ignore lint/a11y/noNoninteractiveTabindex: a scroll area must take the keyboard. */}
      <div ref={scroller} tabIndex={0} className="max-h-[32rem] overflow-auto" data-testid="import-rows-scroll">
        {/* biome-ignore lint/a11y/useSemanticElements: virtualized rows are positioned, which a table cannot be. */}
        <div role="table" aria-label={label} aria-rowcount={-1} className={minWidth}>
          {/* biome-ignore lint/a11y/useSemanticElements: see above. */}
          {/* biome-ignore lint/a11y/useFocusableInteractive: a header row is not a control. */}
          <div role="row" className={`${grid} bg-card sticky top-0 z-10 border-b py-3 text-sm font-semibold`}>
            {headers.map((header) => (
              // biome-ignore lint/a11y/useSemanticElements: see above.
              // biome-ignore lint/a11y/useFocusableInteractive: a header is not a control.
              <div key={header} role="columnheader">
                {header}
              </div>
            ))}
          </div>
          <div className="relative" style={{ height: virtual.getTotalSize() }}>
            {items.map((item) => {
              const row = rows[item.index];
              return row ? (
                <div
                  key={item.key}
                  ref={virtual.measureElement}
                  data-index={item.index}
                  className="absolute top-0 left-0 w-full"
                  style={{ transform: `translateY(${item.start}px)` }}
                >
                  {renderRow(row)}
                </div>
              ) : null;
            })}
          </div>
        </div>
      </div>
      {failedMore ? (
        <div role="alert" className="flex items-center gap-3 border-t p-3" data-testid="import-rows-more-failed">
          <p className="flex-1 text-sm">{t("imports.preview.loadFailed")}</p>
          <Button size="sm" variant="outline" onClick={onMore}>
            {t("imports.retry")}
          </Button>
        </div>
      ) : null}
    </div>
  );
}

export function CandidateLink({ id }: { id: string }) {
  const { t } = useTranslation();
  return (
    <Link
      to="/candidates/$candidateId"
      params={{ candidateId: id }}
      className="text-primary underline underline-offset-4"
      data-testid="import-row-candidate"
    >
      {t("imports.preview.openCandidate")}
    </Link>
  );
}

/** Who holds a key: a candidate, or an earlier line of the file, which has no candidate to open yet. */
function Holder({ candidateId, line }: { candidateId?: string | null; line?: number | null }) {
  const { t } = useTranslation();
  if (candidateId) return <CandidateLink id={candidateId} />;
  return line == null ? null : <span data-testid="import-row-holder">{t("imports.preview.holderLine", { line })}</span>;
}

function Row({ row }: { row: ImportRow }) {
  const { t } = useTranslation();
  const values = row.values;
  return (
    // biome-ignore lint/a11y/useSemanticElements: see the table above.
    // biome-ignore lint/a11y/useFocusableInteractive: a row is not a control.
    <div role="row" className={`${GRID} border-b py-3 text-sm`} data-testid={`import-row-${row.line}`}>
      <Cell>
        <span className={MONO_CLASSES}>{row.line}</span>
      </Cell>
      <Cell>
        {values?.full_name ? (
          <div className="flex items-center gap-2">
            {/* A new row has no candidate yet, so the name picks its tone. */}
            <PersonAvatar id={row.candidate_id ?? values.full_name} name={values.full_name} size="sm" />
            <span className="min-w-0 font-medium" {...USER_CONTENT}>
              {values.full_name}
            </span>
          </div>
        ) : null}
      </Cell>
      <Cell>
        {[values?.email, values?.phone, values?.linkedin_url].map((key) =>
          key ? (
            <div key={key} className="break-all" {...USER_CONTENT}>
              {key}
            </div>
          ) : null,
        )}
        {values?.tax_id_present ? <div>{t("imports.keys.tax_id")}</div> : null}
      </Cell>
      <Cell>
        <Badge variant={row.action === "error" ? "destructive" : "secondary"} data-testid="import-row-action">
          {t(`imports.preview.actions.${row.action}`)}
        </Badge>
      </Cell>
      <Cell>{row.matched_on.map((key) => t(`imports.keys.${key}`)).join(", ")}</Cell>
      <Cell>
        <Reasons row={row} />
      </Cell>
    </div>
  );
}

export function Cell({ children }: { children: React.ReactNode }) {
  return (
    // biome-ignore lint/a11y/useSemanticElements: see the table above.
    <div role="cell" className="min-w-0 break-words">
      {children}
    </div>
  );
}

export function Reasons({ row }: { row: ImportRow }) {
  const { t } = useTranslation();
  const field = (target: ImportRow["errors"][number]["field"]) => (target ? `${t(`imports.targets.${target}`)}: ` : "");
  return (
    <ul className="flex flex-col gap-1">
      {row.skip_reason ? <li data-testid="import-row-reason">{t(`imports.skip.${row.skip_reason}`)}</li> : null}
      {row.errors.map((error) => (
        <li key={`${error.code}-${error.field ?? ""}`} className="text-destructive" data-testid="import-row-reason">
          {field(error.field)}
          {t(`imports.codes.${error.code}`)} <Holder candidateId={error.candidate_id} line={error.holder_line} />
          {error.conflicts?.map((conflict) => (
            <span
              key={`${conflict.key}-${conflict.candidate_id ?? conflict.holder_line}`}
              className="mr-3 inline-block"
            >
              {t(`imports.keys.${conflict.key}`)}:{" "}
              <Holder candidateId={conflict.candidate_id} line={conflict.holder_line} />
            </span>
          ))}
        </li>
      ))}
      {row.warnings.map((warning) => (
        <li key={warning.code} className="text-muted-foreground" data-testid="import-row-warning">
          {t(`imports.codes.${warning.code}`)}
        </li>
      ))}
      {row.action === "merge" && row.candidate_id ? (
        <li>
          <CandidateLink id={row.candidate_id} />
        </li>
      ) : null}
    </ul>
  );
}
