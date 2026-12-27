import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { isApiError } from "@/lib/api-client";
import { businessUnitMembersQueryOptions, businessUnitQueryOptions } from "@/lib/business-units";

import { ExternalClientBadge } from "./external-client-badge";
import { currencyDisplayName, distanceUnitDisplayName } from "./intl-format";
import { useCountryName } from "./use-country-name";

/** Values from the organization's data, or formatted from it by `Intl`: not app copy. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

const CODE_CLASSES = "text-muted-foreground text-xs tabular-nums";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function Detail({ label, testId, value, code }: { label: string; testId: string; value: string; code?: string }) {
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd className="text-card-foreground flex min-w-0 items-baseline gap-2 text-sm" data-testid={testId}>
        <span className="truncate" {...USER_CONTENT}>
          {value}
        </span>
        {code ? (
          <span className={CODE_CLASSES} {...USER_CONTENT}>
            {code}
          </span>
        ) : null}
      </dd>
    </div>
  );
}

/**
 * `/business-units/$businessUnitId`: one business unit's details and the people who can act in it
 * (spec §7.6), through the API's business unit scope. What the API answers decides the page
 * (spec §4 "Existence is private", §11 S7 AC 5): a unit of the user's organization they may not read
 * shows the `403` page, and a unit of another organization, or one that does not exist, shows the
 * not-found page.
 */
export function BusinessUnitPage({ businessUnitId }: { businessUnitId: string }) {
  // A path that is not a unit ID cannot name a unit: not found, without asking the API.
  if (!UUID.test(businessUnitId)) {
    return <NotFoundContent />;
  }
  return <BusinessUnitDetails businessUnitId={businessUnitId} />;
}

function BusinessUnitDetails({ businessUnitId }: { businessUnitId: string }) {
  const { t, i18n } = useTranslation();
  const countryName = useCountryName();
  const unit = useQuery(businessUnitQueryOptions(businessUnitId));
  // The members are asked for only once the unit itself is readable.
  const members = useQuery({ ...businessUnitMembersQueryOptions(businessUnitId), enabled: unit.isSuccess });
  const locale = i18n.language;

  if (unit.isPending) {
    return <QueryLoading testId="business-unit-loading" label={t("businessUnit.loading")} />;
  }
  if (unit.isError) {
    if (isApiError(unit.error) && unit.error.status === 404) {
      return <NotFoundContent />;
    }
    return (
      <QueryError
        error={unit.error}
        testId="business-unit-error"
        message={t("businessUnit.loadFailed")}
        retryLabel={t("businessUnit.retry")}
        onRetry={() => void unit.refetch()}
      />
    );
  }

  const data = unit.data;
  return (
    <div data-testid="page-business-unit" data-business-unit-id={data.id} className="flex flex-col">
      <PageHeader
        title={
          <span data-testid="business-unit-name" {...USER_CONTENT}>
            {data.name}
          </span>
        }
        description={t("businessUnit.description")}
      />
      <section
        aria-labelledby="business-unit-details-title"
        className="bg-card mb-6 flex flex-col gap-4 shadow-card rounded-xl border p-5"
      >
        <header className="flex items-center gap-2">
          <h2 id="business-unit-details-title" className="font-display text-card-foreground text-xl font-bold">
            {t("businessUnit.detailsTitle")}
          </h2>
          {data.is_external_client ? <ExternalClientBadge testId="business-unit-external" /> : null}
          {data.archived ? (
            <Badge variant="secondary" className="font-normal" data-testid="business-unit-archived">
              {t("settings.businessUnits.status.archived")}
            </Badge>
          ) : null}
        </header>
        <dl className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
          <Detail
            label={t("overview.unit.country")}
            testId="business-unit-country"
            value={countryName(data.country_code) ?? data.country_code}
            code={data.country_code}
          />
          <Detail
            label={t("overview.unit.currency")}
            testId="business-unit-currency"
            value={currencyDisplayName(locale, data.currency_code)}
            code={data.currency_code}
          />
          <Detail
            label={t("overview.unit.distance")}
            testId="business-unit-distance"
            value={distanceUnitDisplayName(locale, data.distance_unit)}
            code={data.distance_unit}
          />
          <Detail
            label={t("settings.businessUnits.columns.taxId")}
            testId="business-unit-tax-id"
            value={data.tax_id ?? t("settings.businessUnits.noTaxId")}
          />
        </dl>
      </section>
      <section aria-labelledby="business-unit-members-title" className="flex flex-col gap-3">
        <div className="flex flex-col gap-1">
          <h2 id="business-unit-members-title" className="font-display text-foreground text-xl font-bold">
            {t("businessUnit.members.title")}
          </h2>
          <p className="text-muted-foreground text-sm">{t("businessUnit.members.description")}</p>
        </div>
        {members.isPending ? (
          <QueryLoading testId="business-unit-members-loading" label={t("businessUnit.members.loading")} />
        ) : null}
        {members.isError ? (
          <QueryError
            error={members.error}
            testId="business-unit-members-error"
            message={t("businessUnit.members.loadFailed")}
            retryLabel={t("businessUnit.retry")}
            onRetry={() => void members.refetch()}
          />
        ) : null}
        {members.data ? (
          <div className="bg-card shadow-card rounded-xl border">
            <Table data-testid="business-unit-members-table">
              <TableHeader>
                <TableRow>
                  <TableHead scope="col">{t("businessUnit.members.columns.name")}</TableHead>
                  <TableHead scope="col">{t("businessUnit.members.columns.email")}</TableHead>
                  <TableHead scope="col">{t("businessUnit.members.columns.access")}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {members.data.map((member) => (
                  <TableRow key={member.user_id} data-testid={`business-unit-member-${member.user_id}`}>
                    <TableCell className="font-medium">
                      <span data-testid="business-unit-member-name" {...USER_CONTENT}>
                        {member.display_name ?? t("businessUnit.members.masked")}
                      </span>
                    </TableCell>
                    <TableCell>
                      <span data-testid="business-unit-member-email" {...USER_CONTENT}>
                        {member.email ?? t("businessUnit.members.masked")}
                      </span>
                    </TableCell>
                    <TableCell data-testid="business-unit-member-access" data-access={member.access}>
                      {member.access === "organization"
                        ? t("businessUnit.members.organizationAccess")
                        : t(`settings.roles.roleNames.${member.access}`)}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </div>
        ) : null}
      </section>
    </div>
  );
}
