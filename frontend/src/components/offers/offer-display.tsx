import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { Badge } from "@/components/ui/badge";
import { minorToDecimal } from "@/lib/jobs/money";
import { currencyExponent } from "@/lib/jobs/reference-data";
import type { OfferStatus } from "@/lib/offers/api";
import { letterBlocks } from "@/lib/offers/letter";

const VARIANTS: Record<OfferStatus, "default" | "secondary" | "outline"> = {
  draft: "outline",
  pending_approver: "secondary",
  approved: "default",
  sent_to_candidate: "default",
  accepted: "default",
  declined: "outline",
  withdrawn: "outline",
};

export function OfferStatusBadge({ status, testId }: { status: OfferStatus; testId: string }) {
  const { t } = useTranslation();
  return (
    <Badge variant={VARIANTS[status]} className="font-normal" data-status={status} data-testid={testId}>
      {t(`offers.statuses.${status}`)}
    </Badge>
  );
}

/** An amount in minor units, formatted for the UI locale, or `null` when unset. */
export function useFormatAmount(locale?: string) {
  const { i18n } = useTranslation();
  return (value: number | null | undefined, currency: string | null | undefined): string | null => {
    const exponent = currency ? currencyExponent(currency) : undefined;
    if (value === null || value === undefined || !currency || exponent === undefined) return null;
    return new Intl.NumberFormat(locale ?? i18n.language, {
      style: "currency",
      currency,
      minimumFractionDigits: exponent,
      maximumFractionDigits: exponent,
    }).format(minorToDecimal(value, exponent) as `${number}`);
  };
}

/** A calendar date, which has no time zone, in the UI locale. */
export function useFormatDay(locale?: string) {
  const { i18n } = useTranslation();
  return (day: string) =>
    new Intl.DateTimeFormat(locale ?? i18n.language, { dateStyle: "medium", timeZone: "UTC" }).format(
      new Date(`${day}T00:00:00Z`),
    );
}

export function LetterText({ text, testId }: { text: string; testId: string }) {
  return (
    <div
      {...USER_CONTENT}
      data-testid={testId}
      className="bg-card space-y-3 shadow-card rounded-xl border p-5 text-sm break-words"
    >
      {letterBlocks(text).map((block, index) =>
        block.kind === "list" ? (
          // biome-ignore lint/suspicious/noArrayIndexKey: The blocks of a text have no other identity.
          <ul key={index} className="list-disc pl-5">
            {block.items.map((item, at) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: The items of a text have no other identity.
              <li key={at}>{item}</li>
            ))}
          </ul>
        ) : (
          // biome-ignore lint/suspicious/noArrayIndexKey: The blocks of a text have no other identity.
          <p key={index} className="whitespace-pre-line">
            {block.text}
          </p>
        ),
      )}
    </div>
  );
}

/** Shown in an editor or dialog whose offer is no longer the application's current one. */
export function ReplacedNotice() {
  const { t } = useTranslation();
  return (
    <p role="alert" data-testid="offer-replaced" className="text-destructive mr-auto text-sm font-medium">
      {t("offers.replaced")}
    </p>
  );
}
