import { useCountryName } from "@/components/business-units/use-country-name";
import type { Job } from "@/lib/jobs/api";

import { USER_CONTENT } from "./user-content";

/**
 * A job's location (job requisitions spec §5.1): the city and the subdivision code as entered, and
 * the country's name from the locale bundles.
 */
export function JobLocation({
  location,
  testId,
  locale,
}: {
  location: Job["location"];
  testId: string;
  locale?: Job["language"];
}) {
  const countryName = useCountryName(locale);
  return (
    <span className="flex flex-wrap items-baseline gap-x-2" data-testid={testId}>
      {location.city ? (
        <span data-testid={`${testId}-city`} {...USER_CONTENT}>
          {location.city}
        </span>
      ) : null}
      {location.subdivision_code ? (
        <span
          className="text-muted-foreground font-mono text-xs"
          data-testid={`${testId}-subdivision`}
          {...USER_CONTENT}
        >
          {location.subdivision_code}
        </span>
      ) : null}
      <span data-testid={`${testId}-country`}>{countryName(location.country_code) ?? location.country_code}</span>
      {location.postal_code ? (
        <span
          className="text-muted-foreground font-mono text-xs"
          data-testid={`${testId}-postal-code`}
          {...USER_CONTENT}
        >
          {location.postal_code}
        </span>
      ) : null}
    </span>
  );
}
