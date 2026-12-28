import { useMemo } from "react";

import { createColumnHelper, flexRender, getCoreRowModel, useReactTable } from "@tanstack/react-table";

import { UserSearch } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import type { TalentItem, TalentResult } from "@/lib/talent-pool";

import { Contact } from "./contact";

const column = createColumnHelper<TalentItem>();

function useColumns() {
  const { t, i18n } = useTranslation();
  return useMemo(() => {
    const number = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 1 });
    return [
      column.accessor("rank", {
        header: t("talentPool.columns.rank"),
        cell: (info) => <span className={MONO_CLASSES}>{info.getValue()}</span>,
      }),
      column.accessor("candidate", {
        header: t("talentPool.columns.candidate"),
        cell: (info) => <Contact candidate={info.getValue()} testId="talent-candidate" />,
      }),
      column.accessor("latest_position", {
        header: t("talentPool.columns.position"),
        cell: (info) => {
          const position = info.getValue();
          return position ? (
            <span className="flex flex-col" {...USER_CONTENT}>
              <span>{position.title}</span>
              <span className={`${MONO_CLASSES} text-muted-foreground`}>
                {position.start} – {position.end ?? t("talentPool.present")}
              </span>
            </span>
          ) : (
            <span className="text-muted-foreground">{t("candidates.notGiven")}</span>
          );
        },
      }),
      column.accessor("justification.experience_years", {
        id: "experience",
        header: t("talentPool.columns.experience"),
        cell: (info) => (
          <span className={`${MONO_CLASSES} whitespace-nowrap`}>
            {t("talentPool.years", { count: info.getValue() })}
          </span>
        ),
      }),
      column.accessor("justification.distance", {
        id: "distance",
        header: t("talentPool.columns.distance"),
        cell: (info) => {
          const distance = info.getValue();
          return distance ? (
            <span className={`${MONO_CLASSES} whitespace-nowrap`}>
              {number.format(distance.value)} {distance.unit}
            </span>
          ) : (
            <span className="text-muted-foreground">—</span>
          );
        },
      }),
      column.accessor("justification.matched_skills", {
        id: "skills",
        header: t("talentPool.columns.skills"),
        cell: (info) => {
          const skills = info.getValue();
          if (skills === null) {
            return <span className="text-muted-foreground italic">{t("candidates.masked")}</span>;
          }
          return skills.length > 0 ? (
            <span {...USER_CONTENT}>{skills.map((skill) => skill.skill).join(", ")}</span>
          ) : (
            <span className="text-muted-foreground">—</span>
          );
        },
      }),
      column.display({
        id: "why",
        header: () => <span className="sr-only">{t("talentPool.why.action")}</span>,
        cell: (info) => <Why item={info.row.original} />,
      }),
    ];
  }, [t, i18n.language]);
}

/** The justification the server computed from the same row, with no AI call (spec §6.5). */
function Why({ item }: { item: TalentItem }) {
  const { t } = useTranslation();
  const { semantic, text, matched_skills: skills, preferences } = item.justification;
  const rows = [
    {
      id: "semantic",
      value: semantic
        ? t("talentPool.why.semanticValue", { rank: semantic.rank, similarity: semantic.similarity })
        : t("talentPool.why.notRanked"),
    },
    { id: "text", value: text ? t("talentPool.why.rankValue", { rank: text.rank }) : t("talentPool.why.notRanked") },
    { id: "pay", value: preferences ? t(`talentPool.why.preference.${preferences.pay}`) : t("candidates.masked") },
    {
      id: "contractType",
      value: preferences ? t(`talentPool.why.preference.${preferences.contract_type}`) : t("candidates.masked"),
    },
  ] as const;
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button variant="ghost" size="sm" data-testid={`talent-why-${item.rank}`}>
          {t("talentPool.why.action")}
        </Button>
      </PopoverTrigger>
      <PopoverContent data-testid="talent-why-content">
        <dl className="grid gap-2">
          {rows.map((row) => (
            <div key={row.id} className="flex justify-between gap-3" data-testid={`talent-why-${row.id}`}>
              <dt className="text-muted-foreground">{t(`talentPool.why.${row.id}`)}</dt>
              <dd className="text-right">{row.value}</dd>
            </div>
          ))}
          <div className="flex flex-col gap-1" data-testid="talent-why-skills">
            <dt className="text-muted-foreground">{t("talentPool.columns.skills")}</dt>
            <dd>
              {skills === null ? (
                t("candidates.masked")
              ) : skills.length === 0 ? (
                "—"
              ) : (
                <ul {...USER_CONTENT}>
                  {skills.map((skill) => (
                    <li key={`${skill.chip}:${skill.skill}`} className="flex justify-between gap-3">
                      <span>{skill.skill}</span>
                      <span className={MONO_CLASSES}>{skill.last_used}</span>
                    </li>
                  ))}
                </ul>
              )}
            </dd>
          </div>
        </dl>
      </PopoverContent>
    </Popover>
  );
}

type Props = {
  result: TalentResult;
  disabled: boolean;
  onFirst: (() => void) | undefined;
  onPrevious: (() => void) | undefined;
  onNext: (() => void) | undefined;
};

export function ResultsTable({ result, disabled, onFirst, onPrevious, onNext }: Props) {
  const { t } = useTranslation();
  const columns = useColumns();
  // The server ranks and pages; the table only renders the page it was given.
  const table = useReactTable({ data: result.items, columns, getCoreRowModel: getCoreRowModel() });

  return (
    <div className="flex flex-col gap-3" aria-busy={disabled}>
      {result.semantic === "unavailable" ? (
        <p role="status" className="bg-muted rounded-md border p-3 text-sm" data-testid="talent-semantic-unavailable">
          {t("talentPool.semanticUnavailable")}
        </p>
      ) : null}
      {result.items.length === 0 ? (
        <div data-testid="talent-empty">
          <EmptyState
            icon={UserSearch}
            title={t("talentPool.empty.title")}
            description={t("talentPool.empty.description")}
          />
        </div>
      ) : (
        <>
          <p className="text-muted-foreground text-sm" data-testid="talent-total">
            {t("talentPool.total", { count: result.total })}
          </p>
          <div className="bg-card overflow-x-auto shadow-card rounded-xl border">
            <Table data-testid="talent-results">
              <TableHeader>
                {table.getHeaderGroups().map((group) => (
                  <TableRow key={group.id}>
                    {group.headers.map((header) => (
                      <TableHead key={header.id} scope="col">
                        {flexRender(header.column.columnDef.header, header.getContext())}
                      </TableHead>
                    ))}
                  </TableRow>
                ))}
              </TableHeader>
              <TableBody>
                {table.getRowModel().rows.map((row) => (
                  <TableRow key={row.original.candidate.id} data-testid={`talent-row-${row.original.candidate.id}`}>
                    {row.getVisibleCells().map((cell) => (
                      <TableCell key={cell.id} className="max-w-64 align-top whitespace-normal">
                        {flexRender(cell.column.columnDef.cell, cell.getContext())}
                      </TableCell>
                    ))}
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </div>
        </>
      )}
      {onFirst || onPrevious || onNext ? (
        <div className="flex justify-end gap-2">
          {onFirst ? (
            <Button variant="outline" size="sm" disabled={disabled} onClick={onFirst} data-testid="talent-first">
              {t("talentPool.first")}
            </Button>
          ) : null}
          {onPrevious ? (
            <Button variant="outline" size="sm" disabled={disabled} onClick={onPrevious} data-testid="talent-previous">
              {t("talentPool.previous")}
            </Button>
          ) : null}
          {onNext ? (
            <Button variant="outline" size="sm" disabled={disabled} onClick={onNext} data-testid="talent-next">
              {t("talentPool.next")}
            </Button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
