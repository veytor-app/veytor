/**
 * `/candidates` (consent, privacy, and AI audit spec §9 S9 AC 1): the active unit's candidates,
 * newest first, with their consent per purpose and the date their data is due for anonymization,
 * a search and a single-choice consent-state segmented control kept in the URL (the Deel
 * "Filtering People" pattern), distinct empty-data and no-matches states, and "Add candidate" for users with
 * `candidates.manage` in the unit. The API list takes no search or consent parameter, so the
 * page fetches the unit's candidates and filters them with `list-filters.ts`.
 */
import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Plus, Search, Users, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { type Candidate, candidatesQueryOptions } from "@/lib/candidates";
import { type ConsentFilter, filterCandidates, hasActiveFilters } from "@/lib/list-filters";

import { CandidateContact, CandidateName } from "./candidate-name";
import { ConsentSummary } from "./consent-summary";
import { CreateCandidateDialog } from "./create-candidate-dialog";

export type CandidatesFilters = { query: string; consent: ConsentFilter | null };

/** The consent segments: no filter, every purpose granted, or not every purpose granted. */
const CONSENT_SEGMENTS: readonly { value: ConsentFilter | null; suffix: "any" | "allGranted" | "notAllGranted" }[] = [
  { value: null, suffix: "any" },
  { value: "all_granted", suffix: "allGranted" },
  { value: "any_not_granted", suffix: "notAllGranted" },
];

export type CandidatesPageProps = {
  filters: CandidatesFilters;
  onFiltersChange: (filters: CandidatesFilters) => void;
};

export function CandidatesPage({ filters, onFiltersChange }: CandidatesPageProps) {
  const { t } = useTranslation();
  const me = useMe();
  const { unit } = useActiveBusinessUnit();
  const [creating, setCreating] = useState(false);
  const canManage = hasUnitPermission(me, unit?.id, "candidates.manage");

  return (
    <div data-testid="page-candidates" className="flex flex-col">
      <PageHeader
        title={t("nav.candidates")}
        description={t("candidates.description")}
        actions={
          canManage ? (
            <Button size="sm" onClick={() => setCreating(true)} data-testid="candidate-create">
              <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("candidates.addCandidate")}
            </Button>
          ) : null
        }
      />
      {/* One list per unit: switching units never shows the previous unit's candidates. */}
      {unit ? (
        <CandidatesList key={unit.id} businessUnitId={unit.id} filters={filters} onFiltersChange={onFiltersChange} />
      ) : null}
      {unit && canManage ? (
        <CreateCandidateDialog businessUnitId={unit.id} open={creating} onOpenChange={setCreating} />
      ) : null}
    </div>
  );
}

function CandidatesList({
  businessUnitId,
  filters,
  onFiltersChange,
}: CandidatesPageProps & { businessUnitId: string }) {
  const { t } = useTranslation();
  const candidates = useQuery(candidatesQueryOptions(businessUnitId));
  const all = candidates.data?.items ?? [];
  const visible = filterCandidates(all, filters);
  const active = hasActiveFilters({ query: filters.query, selected: filters.consent ? [filters.consent] : [] });
  const clear = () => onFiltersChange({ query: "", consent: null });

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2" data-testid="candidates-filters">
        <div className="relative w-full max-w-xs">
          <Search
            size={16}
            strokeWidth={1.75}
            aria-hidden="true"
            className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2"
          />
          <label htmlFor="candidates-search" className="sr-only">
            {t("candidates.filters.searchLabel")}
          </label>
          <Input
            id="candidates-search"
            type="search"
            value={filters.query}
            placeholder={t("candidates.filters.searchPlaceholder")}
            data-testid="candidates-search"
            className="pl-8"
            onChange={(event) => onFiltersChange({ ...filters, query: event.target.value })}
          />
        </div>
        <div
          role="radiogroup"
          aria-label={t("candidates.filters.consentLabel")}
          data-testid="candidates-consent-filter"
          className="bg-secondary inline-flex items-center gap-1 rounded-full p-1"
        >
          {CONSENT_SEGMENTS.map((segment) => {
            const id = `candidates-consent-${segment.value ?? "any"}`;
            return (
              <span key={id} className="relative">
                <input
                  id={id}
                  type="radio"
                  name="candidates-consent"
                  value={segment.value ?? ""}
                  checked={filters.consent === segment.value}
                  data-testid={`${id}-input`}
                  className="peer sr-only"
                  onChange={() => onFiltersChange({ ...filters, consent: segment.value })}
                />
                <label
                  htmlFor={id}
                  data-testid={`${id}-option`}
                  className="text-muted-foreground hover:text-foreground peer-checked:bg-primary peer-checked:text-primary-foreground peer-focus-visible:ring-ring flex cursor-pointer items-center rounded-full px-3 py-1 text-sm whitespace-nowrap peer-focus-visible:ring-2"
                >
                  {t(`candidates.filters.consentSegments.${segment.suffix}`)}
                </label>
              </span>
            );
          })}
        </div>
        <span className="text-muted-foreground text-sm" aria-live="polite" data-testid="candidates-result-count">
          {t("common.filters.results", { count: visible.length })}
        </span>
        {active ? (
          <Button variant="ghost" size="sm" className="ml-auto" data-testid="candidates-clear" onClick={clear}>
            <X size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("common.filters.clear")}
          </Button>
        ) : null}
      </div>
      {candidates.isPending ? <QueryLoading testId="candidates-loading" label={t("candidates.loading")} /> : null}
      {candidates.isError ? (
        <QueryError
          error={candidates.error}
          testId="candidates-error"
          message={t("candidates.loadFailed")}
          retryLabel={t("candidates.retry")}
          onRetry={() => void candidates.refetch()}
        />
      ) : null}
      {candidates.data && all.length === 0 ? (
        <EmptyState icon={Users} title={t("candidates.empty.title")} description={t("candidates.empty.description")} />
      ) : null}
      {candidates.data && all.length > 0 && visible.length === 0 ? (
        <EmptyState
          icon={Users}
          title={t("candidates.emptyFiltered.title")}
          description={t("candidates.emptyFiltered.description")}
          action={
            <Button variant="outline" size="sm" onClick={clear} data-testid="candidates-empty-clear">
              {t("common.filters.clear")}
            </Button>
          }
        />
      ) : null}
      {candidates.data && visible.length > 0 ? (
        <div className="bg-card overflow-x-auto rounded-md border">
          <Table data-testid="candidates-table">
            <TableHeader>
              <TableRow>
                <TableHead scope="col">{t("candidates.columns.name")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.email")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.consent")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.retentionUntil")}</TableHead>
                <TableHead scope="col">{t("candidates.columns.added")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {visible.map((candidate) => (
                <CandidateRow key={candidate.id} candidate={candidate} />
              ))}
            </TableBody>
          </Table>
        </div>
      ) : null}
    </div>
  );
}

function CandidateRow({ candidate }: { candidate: Candidate }) {
  const formatDate = useFormatDate();
  return (
    <TableRow data-testid={`candidate-row-${candidate.id}`}>
      <TableCell className="max-w-64 align-top whitespace-normal">
        <Link
          to="/candidates/$candidateId"
          params={{ candidateId: candidate.id }}
          className="text-foreground block truncate font-medium underline-offset-4 hover:underline"
          data-testid="candidate-row-link"
          // The cell truncates long names; the title shows the whole name on hover (FRONTEND_GUIDELINES §3.A).
          // The title is the candidate's name, so the link is user content; the erased placeholder is not.
          {...(candidate.full_name == null ? {} : { title: candidate.full_name, ...USER_CONTENT })}
        >
          <CandidateName candidate={candidate} testId="candidate-row-name" />
        </Link>
      </TableCell>
      <TableCell className="max-w-64 align-top text-sm break-all whitespace-normal">
        <CandidateContact candidate={candidate} field="email" testId="candidate-row-email" />
      </TableCell>
      <TableCell className="align-top">
        <ConsentSummary consents={candidate.consents} testIdPrefix="candidate-row-consent" />
      </TableCell>
      <TableCell className={`${MONO_CLASSES} align-top`} data-testid="candidate-row-retention" {...USER_CONTENT}>
        {formatDate(candidate.retention_until)}
      </TableCell>
      <TableCell className={`${MONO_CLASSES} align-top`} data-testid="candidate-row-added" {...USER_CONTENT}>
        {formatDate(candidate.created_at)}
      </TableCell>
    </TableRow>
  );
}
