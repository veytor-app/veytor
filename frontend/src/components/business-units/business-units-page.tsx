import { useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { Archive, ArchiveRestore, Pencil, Plus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { type BusinessUnit, businessUnitsQueryOptions } from "@/lib/business-units";
import { cn } from "@/lib/utils";

import { ArchiveDialog, type ArchiveRequest } from "./archive-dialog";
import { BusinessUnitFormDialog } from "./business-unit-form-dialog";
import { ExternalClientBadge } from "./external-client-badge";
import { useCountryName } from "./use-country-name";

/**
 * Values from the organization's data (names, codes, tax IDs): not app copy from a locale bundle,
 * so the browser does not translate them and the E2E string audit skips them.
 */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

const CODE_CLASSES = "text-xs tabular-nums";

type FormState = { open: boolean; unit: BusinessUnit | null };

function UnitRow({
  unit,
  onEdit,
  onArchive,
}: {
  unit: BusinessUnit;
  onEdit: (unit: BusinessUnit) => void;
  onArchive: (request: ArchiveRequest) => void;
}) {
  const { t } = useTranslation();
  const countryName = useCountryName();

  return (
    <TableRow
      data-testid={`business-unit-row-${unit.id}`}
      data-archived={unit.archived}
      className={cn(unit.archived && "text-muted-foreground")}
    >
      <TableCell className="max-w-64">
        <div className="flex min-w-0 items-center gap-2">
          <span className="truncate font-medium" data-testid="business-unit-row-name" {...USER_CONTENT}>
            {unit.name}
          </span>
          {unit.is_external_client ? <ExternalClientBadge testId="business-unit-row-external" /> : null}
        </div>
      </TableCell>
      <TableCell>
        <div className="flex items-baseline gap-2">
          <span data-testid="business-unit-row-country">{countryName(unit.country_code) ?? unit.country_code}</span>
          <span className={cn(CODE_CLASSES, "text-muted-foreground")} {...USER_CONTENT}>
            {unit.country_code}
          </span>
        </div>
      </TableCell>
      <TableCell data-testid="business-unit-row-tax-id">
        {unit.tax_id ? (
          <span className={CODE_CLASSES} {...USER_CONTENT}>
            {unit.tax_id}
          </span>
        ) : (
          <span className="text-muted-foreground">{t("settings.businessUnits.noTaxId")}</span>
        )}
      </TableCell>
      <TableCell>
        <span className={CODE_CLASSES} data-testid="business-unit-row-currency" {...USER_CONTENT}>
          {unit.currency_code}
        </span>
      </TableCell>
      <TableCell>
        <span className={CODE_CLASSES} data-testid="business-unit-row-distance" {...USER_CONTENT}>
          {unit.distance_unit}
        </span>
      </TableCell>
      <TableCell>
        <Badge
          variant={unit.archived ? "secondary" : "outline"}
          className="font-normal"
          data-testid="business-unit-row-status"
        >
          {unit.archived ? t("settings.businessUnits.status.archived") : t("settings.businessUnits.status.active")}
        </Badge>
      </TableCell>
      <TableCell className="text-right">
        <div className="flex justify-end gap-1">
          <Button
            variant="ghost"
            size="icon"
            onClick={() => onEdit(unit)}
            aria-label={t("settings.businessUnits.actions.edit", { name: unit.name })}
            data-testid="business-unit-edit"
          >
            <Pencil size={16} strokeWidth={1.75} aria-hidden="true" />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            onClick={() => onArchive({ unit, archive: !unit.archived })}
            aria-label={
              unit.archived
                ? t("settings.businessUnits.actions.unarchive", { name: unit.name })
                : t("settings.businessUnits.actions.archive", { name: unit.name })
            }
            data-testid={unit.archived ? "business-unit-unarchive" : "business-unit-archive"}
          >
            {unit.archived ? (
              <ArchiveRestore size={16} strokeWidth={1.75} aria-hidden="true" />
            ) : (
              <Archive size={16} strokeWidth={1.75} aria-hidden="true" />
            )}
          </Button>
        </div>
      </TableCell>
    </TableRow>
  );
}

/**
 * `/settings/business-units` (spec §11 S5 AC 3): every unit of the organization, archived ones
 * included, with create, edit, archive, and unarchive. Needs `business_units.manage`.
 */
export function BusinessUnitsPage() {
  const { t } = useTranslation();
  const units = useQuery(businessUnitsQueryOptions());
  const [form, setForm] = useState<FormState>({ open: false, unit: null });
  const [archiveRequest, setArchiveRequest] = useState<ArchiveRequest | null>(null);

  return (
    <div data-testid="page-settings-business-units" className="flex flex-col">
      <PageHeader
        title={t("nav.settingsBusinessUnits")}
        description={t("settings.businessUnits.description")}
        actions={
          <Button size="sm" onClick={() => setForm({ open: true, unit: null })} data-testid="business-unit-create">
            <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("settings.businessUnits.create")}
          </Button>
        }
      />
      {units.isPending ? (
        <QueryLoading testId="business-units-loading" label={t("settings.businessUnits.loading")} />
      ) : null}
      {units.isError ? (
        <QueryError
          error={units.error}
          testId="business-units-error"
          message={t("settings.businessUnits.loadFailed")}
          retryLabel={t("settings.businessUnits.retry")}
          onRetry={() => void units.refetch()}
        />
      ) : null}
      {units.data ? (
        <div className="bg-card shadow-card rounded-xl border">
          <Table data-testid="business-units-table">
            <TableHeader>
              <TableRow>
                <TableHead scope="col">{t("settings.businessUnits.columns.name")}</TableHead>
                <TableHead scope="col">{t("settings.businessUnits.columns.country")}</TableHead>
                <TableHead scope="col">{t("settings.businessUnits.columns.taxId")}</TableHead>
                <TableHead scope="col">{t("settings.businessUnits.columns.currency")}</TableHead>
                <TableHead scope="col">{t("settings.businessUnits.columns.distance")}</TableHead>
                <TableHead scope="col">{t("settings.businessUnits.columns.status")}</TableHead>
                <TableHead scope="col" className="text-right">
                  {t("settings.businessUnits.columns.actions")}
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {units.data.map((unit) => (
                <UnitRow
                  key={unit.id}
                  unit={unit}
                  onEdit={(selected) => setForm({ open: true, unit: selected })}
                  onArchive={setArchiveRequest}
                />
              ))}
            </TableBody>
          </Table>
        </div>
      ) : null}
      <BusinessUnitFormDialog
        unit={form.unit}
        open={form.open}
        onOpenChange={(open) => setForm((current) => ({ ...current, open }))}
      />
      <ArchiveDialog request={archiveRequest} onClose={() => setArchiveRequest(null)} />
    </div>
  );
}
