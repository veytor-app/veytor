import { useEffect, useRef, useState } from "react";

import { useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { type ColumnDef, flexRender, getCoreRowModel, useReactTable } from "@tanstack/react-table";

import { Mail, MessageCircle, MessageSquare } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { CandidateNotice, RecordNoticeDialog } from "@/components/candidates/candidate-notice";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

import { type Prospect, type Scope, sourcingKey } from "./api";

function Details({ prospect }: { prospect: Prospect }) {
  const { t } = useTranslation();
  const { candidate, sourcing_profile: profile } = prospect;
  const facts = {
    full_name: candidate.full_name,
    email: candidate.email,
    phone: candidate.phone,
    country_code: candidate.country_code,
    ...profile,
    skills: profile?.skills.join(", "),
  };
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button size="xs" variant="outline" data-testid={`sourcing-why-${prospect.id}`}>
          {t("sourcing.why")}
        </Button>
      </PopoverTrigger>
      <PopoverContent className="max-h-[70dvh] overflow-auto wrap-anywhere">
        <dl className="grid gap-2">
          {Object.entries(facts).map(
            ([key, value]) =>
              value && (
                <div key={key}>
                  <dt className="text-muted-foreground">
                    {t(`sourcing.${key}`, { defaultValue: t("sourcing.unknown") })}
                  </dt>
                  <dd>{value}</dd>
                </div>
              ),
          )}
        </dl>
      </PopoverContent>
    </Popover>
  );
}
function Enrollment({ row }: { row: Prospect }) {
  const { t, i18n } = useTranslation();
  const enrollment = row.enrollment;
  if (!enrollment) return null;
  const { reply_channel: channel, status, next_send_at: next } = enrollment;
  const Icon =
    channel === "email" ? Mail : channel === "sms" ? MessageSquare : channel === "whatsapp" ? MessageCircle : null;
  const viewer = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const recipient = row.sourcing_profile?.timezone;
  const zones = recipient && recipient !== viewer ? [recipient, viewer] : [viewer];
  return (
    <div className="grid gap-1">
      <span>{enrollment.sequence_name}</span>
      <Badge variant="secondary">
        {Icon && <Icon aria-hidden="true" strokeWidth={1.75} />}
        {t(`sourcing.${status}`, { defaultValue: t("sourcing.unknown") })}
        {channel && ` ${t(`sourcing.${channel}`, { defaultValue: "" })}`}
      </Badge>
      {next &&
        zones.map((timeZone) =>
          Intl.supportedValuesOf("timeZone").includes(timeZone) || timeZone === "UTC" ? (
            <time key={timeZone} dateTime={next} className="tabular-nums">
              {new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium", timeStyle: "short", timeZone }).format(
                new Date(next),
              )}{" "}
              {timeZone}
            </time>
          ) : null,
        )}
    </div>
  );
}
export function ProspectTable({
  items,
  more,
  load,
  scope,
  canRecord,
}: {
  items: Prospect[];
  more: boolean;
  load: () => void;
  scope: Scope;
  canRecord: boolean;
}) {
  const client = useQueryClient();
  // Table cells remount when the list refreshes. Keep the recording dialog outside the cells.
  const [recording, setRecording] = useState<Prospect["candidate"]>();
  const refresh = () => client.invalidateQueries({ queryKey: [...sourcingKey(scope), "prospects"] });
  const { t } = useTranslation();
  const sentinel = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!more || !sentinel.current) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) load();
    });
    observer.observe(sentinel.current);
    return () => observer.disconnect();
  }, [load, more]);
  const columns: ColumnDef<Prospect>[] = [
    {
      id: "candidate",
      header: t("sourcing.full_name"),
      cell: ({
        row: {
          original: { candidate, id },
        },
      }) => (
        <div className="flex items-start gap-3">
          <PersonAvatar id={candidate.id} name={candidate.full_name} />
          <div className="grid min-w-0 gap-1">
            <Link
              className="text-primary font-medium wrap-anywhere underline-offset-4 hover:underline"
              data-testid={`sourcing-candidate-${id}`}
              to="/candidates/$candidateId"
              params={{ candidateId: candidate.id }}
            >
              {candidate.full_name ?? t("sourcing.hidden")}
            </Link>
            <CandidateNotice
              candidate={{ ...candidate, business_unit_id: scope.business_unit_id }}
              canManage={canRecord && !candidate.anonymized}
              onRecord={() => setRecording(candidate)}
            />
          </div>
        </div>
      ),
    },
    {
      id: "work",
      header: t("sourcing.work"),
      cell: ({
        row: {
          original: { sourcing_profile: p },
        },
      }) => (
        <div>
          {p?.current_title}
          <div className="text-muted-foreground">{p?.current_company}</div>
        </div>
      ),
    },
    {
      id: "source",
      header: t("sourcing.source_label"),
      cell: ({ row: { original } }) => original.sourcing_profile?.source_label,
    },
    {
      id: "status",
      header: t("sourcing.status"),
      cell: ({ row: { original } }) => (
        <div className="grid gap-2">
          <Badge variant="outline" className="max-w-full wrap-normal whitespace-normal">
            {t(`sourcing.${original.status}`)}
          </Badge>
          <Enrollment row={original} />
        </div>
      ),
    },
    { id: "facts", header: t("sourcing.facts"), cell: ({ row: { original } }) => <Details prospect={original} /> },
  ];
  const table = useReactTable({ data: items, columns, getRowId: (row) => row.id, getCoreRowModel: getCoreRowModel() });
  return (
    <div className="bg-card shadow-card rounded-xl border" data-testid="sourcing-list">
      <Table className="table-fixed">
        <colgroup className="hidden lg:table-column-group">
          <col className="w-[30%]" />
          <col className="w-[18%]" />
          <col className="w-[16%]" />
          <col className="w-1/5" />
          <col className="w-[16%]" />
        </colgroup>
        <TableHeader className="hidden lg:table-header-group">
          {table.getHeaderGroups().map((group) => (
            <TableRow key={group.id}>
              {group.headers.map((header) => (
                <TableHead key={header.id} className="whitespace-normal">
                  {flexRender(header.column.columnDef.header, header.getContext())}
                </TableHead>
              ))}
            </TableRow>
          ))}
        </TableHeader>
        <TableBody>
          {table.getRowModel().rows.map((row) => (
            <TableRow key={row.id} className="grid gap-1 p-3 lg:table-row" data-testid={`sourcing-row-${row.id}`}>
              {row.getVisibleCells().map((cell) => (
                <TableCell
                  key={cell.id}
                  className={`wrap-anywhere whitespace-normal ${(cell.column.id === "source" && !row.original.sourcing_profile?.source_label) || (cell.column.id === "work" && !row.original.sourcing_profile?.current_title && !row.original.sourcing_profile?.current_company) ? "hidden lg:table-cell" : ""}`}
                >
                  {flexRender(cell.column.columnDef.cell, cell.getContext())}
                </TableCell>
              ))}
            </TableRow>
          ))}
        </TableBody>
      </Table>
      {recording && canRecord && (
        <RecordNoticeDialog
          candidate={{ ...recording, business_unit_id: scope.business_unit_id }}
          onRefresh={refresh}
          onClose={() => setRecording(undefined)}
        />
      )}
      {more && (
        <Button ref={sentinel} onClick={load} data-testid="sourcing-more" variant="outline">
          {t("sourcing.more")}
        </Button>
      )}
    </div>
  );
}
