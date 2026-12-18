import { Link } from "@tanstack/react-router";

import { ArrowRight, Building2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";

import { ExternalClientBadge } from "./external-client-badge";
import { currencyDisplayName, distanceUnitDisplayName } from "./intl-format";
import { useCountryName } from "./use-country-name";

/**
 * Values from the organization's data, or formatted from it by `Intl` in the active locale: not
 * app copy from a locale bundle, so the browser does not translate them and the E2E string audit
 * skips them. The E2E checks them against `Intl` itself.
 */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

function Detail({ label, testId, value, code }: { label: string; testId: string; value: string; code?: string }) {
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd className="text-card-foreground flex min-w-0 flex-wrap items-baseline gap-2 text-sm" data-testid={testId}>
        <span className="min-w-0 [overflow-wrap:anywhere]" data-testid={`${testId}-name`} {...USER_CONTENT}>
          {value}
        </span>
        {code ? (
          <span
            className="text-muted-foreground font-mono text-xs tabular-nums"
            data-testid={`${testId}-code`}
            {...USER_CONTENT}
          >
            {code}
          </span>
        ) : null}
      </dd>
    </div>
  );
}

/** The Overview's details of the active business unit (spec §11 S5 AC 2). */
export function ActiveUnitCard() {
  const { t, i18n } = useTranslation();
  const countryName = useCountryName();
  const { unit } = useActiveBusinessUnit();
  const locale = i18n.language;

  if (!unit) {
    return (
      <section data-testid="active-business-unit" className="bg-card rounded-md border p-4">
        <p data-testid="active-business-unit-none" className="text-muted-foreground text-sm">
          {t("overview.unit.none")}
        </p>
      </section>
    );
  }

  return (
    <section
      data-testid="active-business-unit"
      aria-labelledby="active-business-unit-title"
      className="bg-card flex flex-col gap-4 rounded-md border p-4"
    >
      <header className="flex items-start gap-3">
        <Building2 size={18} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground mt-0.5 shrink-0" />
        <div className="flex min-w-0 flex-col gap-1">
          <h2 id="active-business-unit-title" className="font-display text-card-foreground text-base font-semibold">
            {t("overview.unit.title")}
          </h2>
          <p className="text-muted-foreground text-sm">{t("overview.unit.description")}</p>
        </div>
        <span className="ml-auto flex shrink-0 items-center gap-2">
          {unit.is_external_client ? <ExternalClientBadge testId="active-unit-external" /> : null}
          <Button asChild variant="outline" size="sm">
            <Link
              to="/business-units/$businessUnitId"
              params={{ businessUnitId: unit.id }}
              data-testid="active-unit-open"
            >
              {t("overview.unit.open")}
              <ArrowRight size={16} strokeWidth={1.75} aria-hidden="true" />
            </Link>
          </Button>
        </span>
      </header>
      <dl className="grid gap-4">
        <Detail label={t("overview.unit.name")} testId="active-unit-name" value={unit.name} />
        <Detail
          label={t("overview.unit.country")}
          testId="active-unit-country"
          value={countryName(unit.country_code) ?? unit.country_code}
          code={unit.country_code}
        />
        <Detail
          label={t("overview.unit.currency")}
          testId="active-unit-currency"
          value={currencyDisplayName(locale, unit.currency_code)}
          code={unit.currency_code}
        />
        <Detail
          label={t("overview.unit.distance")}
          testId="active-unit-distance"
          value={distanceUnitDisplayName(locale, unit.distance_unit)}
          code={unit.distance_unit}
        />
      </dl>
    </section>
  );
}
