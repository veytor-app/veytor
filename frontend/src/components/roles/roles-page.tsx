import { useQuery } from "@tanstack/react-query";

import { Check, Minus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { useMe } from "@/lib/access";
import type { components } from "@/lib/api-types.gen";
import { type RoleMatrix, rolesQueryOptions } from "@/lib/business-units";
import { isTranslationKey } from "@/lib/i18n";
import { hasEnterpriseModule } from "@/lib/license";
import { cn } from "@/lib/utils";

type OrgRole = components["schemas"]["OrgRoleName"];
type UnitRole = components["schemas"]["BusinessUnitRoleName"];
type Permission = RoleMatrix["permissions"][number];

/** A permission ID the bundles do not name yet: shown as it is, as data, not as app copy. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/** One column of the matrix: an organization role or a business unit role. */
type RoleColumn =
  | { kind: "organization"; id: OrgRole; enterprise: false }
  | { kind: "business_unit"; id: UnitRole; enterprise: boolean };

function columnsOf(matrix: RoleMatrix): RoleColumn[] {
  return [
    ...matrix.organization_roles.map((role): RoleColumn => ({ kind: "organization", id: role.id, enterprise: false })),
    ...matrix.business_unit_roles.map(
      (role): RoleColumn => ({ kind: "business_unit", id: role.id, enterprise: role.edition === "enterprise" }),
    ),
  ];
}

function isGranted(permission: Permission, column: RoleColumn): boolean {
  return column.kind === "organization"
    ? permission.organization_roles.includes(column.id)
    : permission.business_unit_roles.includes(column.id);
}

/**
 * The Enterprise mark of `client_reviewer` (license spec §9 S3), with a second mark while the
 * organization's license lacks `white_label_rpo`.
 */
function EnterpriseBadge({ active, roleId }: { active: boolean; roleId: string }) {
  const { t } = useTranslation();

  return (
    <span className="flex flex-col items-center gap-1" data-testid={`role-enterprise-badge-${roleId}`}>
      <Badge variant="outline" className="text-muted-foreground px-2 text-center font-normal whitespace-normal">
        {t("settings.roles.enterprise")}
      </Badge>
      {active ? null : (
        <Badge variant="secondary" className="px-2 font-normal" data-testid={`role-inactive-badge-${roleId}`}>
          {t("settings.roles.inactive")}
        </Badge>
      )}
    </span>
  );
}

function PermissionName({ id }: { id: string }) {
  const { t, i18n } = useTranslation();
  const key = `settings.roles.permissions.${id}`;
  if (isTranslationKey(i18n, key)) {
    return <span>{t(key)}</span>;
  }
  return (
    <span className="font-mono text-xs" {...USER_CONTENT}>
      {id}
    </span>
  );
}

function RoleMatrixTable({ matrix, whiteLabel }: { matrix: RoleMatrix; whiteLabel: boolean }) {
  const { t } = useTranslation();
  const columns = columnsOf(matrix);
  const orgCount = matrix.organization_roles.length;
  const unitCount = matrix.business_unit_roles.length;
  const hasEnterpriseRole = columns.some((column) => column.enterprise);

  return (
    <div className="flex flex-col gap-3">
      <div className="bg-card shadow-card rounded-xl border">
        <Table data-testid="roles-matrix">
          <TableHeader>
            <TableRow>
              <TableHead rowSpan={2} scope="col" className="align-bottom first:pl-5">
                {t("settings.roles.permission")}
              </TableHead>
              <TableHead colSpan={orgCount} scope="colgroup" className="border-l text-center whitespace-normal">
                {t("settings.roles.groups.organization")}
              </TableHead>
              <TableHead colSpan={unitCount} scope="colgroup" className="border-l text-center whitespace-normal">
                {t("settings.roles.groups.businessUnit")}
              </TableHead>
            </TableRow>
            <TableRow>
              {columns.map((column, index) => (
                <TableHead
                  key={column.id}
                  scope="col"
                  data-testid={`role-column-${column.id}`}
                  className={cn(
                    // Long role names wrap, so the pt-BR matrix fits at 1280 px.
                    "h-auto px-1 py-2 text-center first:pl-1 align-bottom tracking-tight whitespace-normal last:pr-3",
                    (index === 0 || index === orgCount) && "border-l",
                  )}
                >
                  <div className="flex flex-col items-center gap-1">
                    <span>{t(`settings.roles.roleNames.${column.id}`)}</span>
                    {column.enterprise ? <EnterpriseBadge active={whiteLabel} roleId={column.id} /> : null}
                  </div>
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>
            {matrix.permissions.map((permission) => (
              <TableRow key={permission.id} data-testid={`role-permission-${permission.id}`}>
                <TableCell className="min-w-36 pr-2 whitespace-normal first:pl-5">
                  <div className="flex flex-col gap-0.5">
                    <PermissionName id={permission.id} />
                    <span className="text-muted-foreground text-xs">
                      {t(`settings.roles.scopes.${permission.scope}`)}
                    </span>
                  </div>
                </TableCell>
                {columns.map((column, index) => {
                  const granted = isGranted(permission, column);
                  return (
                    <TableCell
                      key={column.id}
                      data-testid={`role-cell-${permission.id}-${column.id}`}
                      data-granted={granted}
                      className={cn("px-1 text-center last:pr-3", (index === 0 || index === orgCount) && "border-l")}
                    >
                      {granted ? (
                        <Check size={16} strokeWidth={1.75} aria-hidden="true" className="text-foreground inline" />
                      ) : (
                        <Minus
                          size={16}
                          strokeWidth={1.75}
                          aria-hidden="true"
                          className="text-muted-foreground inline"
                        />
                      )}
                      <span className="sr-only">
                        {granted ? t("settings.roles.granted") : t("settings.roles.notGranted")}
                      </span>
                    </TableCell>
                  );
                })}
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </div>
      {hasEnterpriseRole ? (
        <p data-testid="roles-enterprise-note" className="text-muted-foreground text-xs">
          {whiteLabel ? t("settings.roles.enterpriseNote") : t("settings.roles.inactiveNote")}
        </p>
      ) : null}
    </div>
  );
}

/** The read-only role matrix of `GET /v1/roles` (spec §11 S5 AC 4). */
export function RolesPage() {
  const { t } = useTranslation();
  const me = useMe();
  const roles = useQuery(rolesQueryOptions());

  return (
    <div data-testid="page-settings-roles" className="flex flex-col">
      <PageHeader title={t("nav.settingsRoles")} description={t("settings.roles.description")} />
      {roles.isPending ? <QueryLoading testId="roles-loading" label={t("settings.roles.loading")} /> : null}
      {roles.isError ? (
        <QueryError
          error={roles.error}
          testId="roles-error"
          message={t("settings.roles.loadFailed")}
          retryLabel={t("settings.roles.retry")}
          onRetry={() => void roles.refetch()}
        />
      ) : null}
      {roles.data && me ? (
        <RoleMatrixTable matrix={roles.data} whiteLabel={hasEnterpriseModule(me, "white_label_rpo")} />
      ) : null}
    </div>
  );
}
