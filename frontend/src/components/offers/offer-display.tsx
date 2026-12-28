import { useEffect, useReducer } from "react";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { Badge } from "@/components/ui/badge";
import { minorToDecimal } from "@/lib/jobs/money";
import { currencyExponent } from "@/lib/jobs/reference-data";
import type { Offer, OfferStatus } from "@/lib/offers/api";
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

/** The longest delay a browser timer takes. */
const LONGEST_TIMER = 2 ** 31 - 1;

/** Whether the instant has passed, rendering again when it does. */
function useHasPassed(instant: string): boolean {
  const [, render] = useReducer((count: number) => count + 1, 0);
  const left = Date.parse(instant) - Date.now();
  useEffect(() => {
    if (left <= 0) return;
    const timer = setTimeout(render, Math.min(left, LONGEST_TIMER));
    return () => clearTimeout(timer);
  }, [left]);
  return left <= 0;
}

/**
 * Until when the candidate can answer a sent offer. The status stays after that instant, until a
 * resend or a withdrawal, so the page derives the expiry from `expires_at`.
 */
export function OfferDeadline({ offer }: { offer: Offer }) {
  if (offer.status !== "sent_to_candidate" || !offer.expires_at) return null;
  return <Deadline expiresAt={offer.expires_at} />;
}

function Deadline({ expiresAt }: { expiresAt: string }) {
  const { t } = useTranslation();
  const format = useFormatDateTime();
  const expired = useHasPassed(expiresAt);
  return (
    <p
      data-testid="offer-deadline"
      data-expired={expired}
      className={expired ? "text-destructive text-xs font-medium" : "text-muted-foreground text-xs"}
    >
      {t(expired ? "offers.deadline.expired" : "offers.deadline.answerBy")}{" "}
      <time className="font-mono" dateTime={expiresAt} {...USER_CONTENT}>
        {format(expiresAt)}
      </time>
    </p>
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
