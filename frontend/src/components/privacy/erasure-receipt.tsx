import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import type { ErasureReceipt } from "@/lib/portal";

import { MONO_CLASSES, USER_CONTENT, useFormatDateTime } from "./portal-format";
import { PortalBackLink, PortalPageHeader, PortalRow } from "./portal-section";
/** A completed erasure: the receipt the API answered with, and who held the data. */
export type Erased = { receipt: ErasureReceipt; organizationName: string };

export function ErasureReceiptView({
  organizationSlug,
  erased,
  onBack,
}: {
  organizationSlug: string;
  erased: Erased;
  onBack?: () => void;
}) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const { receipt, organizationName } = erased;
  return (
    <section
      data-testid="privacy-erasure-receipt"
      data-status={receipt.status}
      aria-labelledby="privacy-erasure-receipt-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalPageHeader
        id="privacy-erasure-receipt-title"
        title={t("privacy.erase.receiptTitle")}
        description={t("privacy.erase.receiptDescription")}
      />
      <dl className="bg-card text-card-foreground shadow-card rounded-xl border px-5 py-2">
        <PortalRow label={t("privacy.home.organization")} testId="privacy-erasure-receipt-organization">
          <span {...USER_CONTENT}>{organizationName}</span>
        </PortalRow>
        {receipt.erased_at ? (
          <PortalRow label={t("privacy.erase.erasedAt")} testId="privacy-erasure-receipt-erased-at">
            <span className={MONO_CLASSES} {...USER_CONTENT}>
              {formatDateTime(receipt.erased_at)}
            </span>
          </PortalRow>
        ) : null}
        <PortalRow label={t("privacy.receipt.receiptId")} testId="privacy-erasure-receipt-id">
          <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
            {receipt.request_id}
          </span>
        </PortalRow>
      </dl>
      <p className="text-muted-foreground text-sm" data-testid="privacy-erasure-receipt-signed-out">
        {t("privacy.erase.receiptSignedOut")}
      </p>
      {onBack ? (
        <Button variant="outline" data-testid="privacy-erasure-receipt-back" onClick={onBack}>
          {t("privacy.receipt.back")}
        </Button>
      ) : (
        <PortalBackLink organizationSlug={organizationSlug} testId="privacy-erasure-receipt-back" />
      )}
    </section>
  );
}
