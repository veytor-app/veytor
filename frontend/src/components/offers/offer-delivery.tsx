import type { ParseKeys } from "i18next";
import { useTranslation } from "react-i18next";

import type { Offer } from "@/lib/offers/api";

type Delivery = Offer["deliveries"][number];

/** The latest row of a kind: the API lists them oldest first. */
function latest(offer: Offer, kind: Delivery["kind"]): Delivery | undefined {
  return offer.deliveries.findLast((delivery) => delivery.kind === kind);
}

function emailLine({ status, skip_reason }: Delivery): ParseKeys {
  if (status === "sent") return "offers.delivery.email.sent";
  if (status === "failed") return "offers.delivery.email.failed";
  if (status !== "skipped") return "offers.delivery.email.queued";
  return skip_reason === "recipient_changed"
    ? "offers.delivery.email.recipientChanged"
    : "offers.delivery.email.skipped";
}

function receiptLine({ status, skip_reason }: Delivery): ParseKeys {
  if (status === "sent") return "offers.delivery.receipt.sent";
  if (status === "failed") return "offers.delivery.receipt.failed";
  if (status !== "skipped") return "offers.delivery.receipt.queued";
  if (skip_reason === "no_email") return "offers.delivery.receipt.noEmail";
  return skip_reason === "shared_record" ? "offers.delivery.receipt.sharedRecord" : "offers.delivery.receipt.skipped";
}

/** How the candidate got the offer link and the receipt, or why they did not (spec §7.16). */
export function OfferDeliveries({ offer }: { offer: Offer }) {
  const { t } = useTranslation();
  // A link can be shared, and so asked for, only while the offer waits for its answer.
  const open = offer.status === "sent_to_candidate";
  const sent = latest(offer, "offer_sent");
  const receipt = latest(offer, "offer_accepted_receipt");
  // A contact correction ends every link made before it, whatever the delivery rows still say.
  const changed = open && offer.recipient.changed_since_submission;
  let link: ParseKeys | undefined;
  if (open && offer.link_delivery === "no_email") link = "offers.delivery.noEmail";
  else if (open && offer.link_delivery === "shared")
    link = changed ? "offers.delivery.sharedEarlier" : "offers.delivery.shared";
  else if (open && sent) link = emailLine(sent);
  // The line for a skipped email already says that the contact changed.
  const warn = changed && offer.link_delivery !== "no_email" && link !== "offers.delivery.email.recipientChanged";
  if (!link && !receipt) return null;
  return (
    <div className="bg-card divide-y shadow-card rounded-xl border text-sm">
      {link ? (
        <p className="p-3" data-testid="offer-delivery-link" data-delivery={offer.link_delivery}>
          {t(link)}
        </p>
      ) : null}
      {warn ? (
        <p className="text-destructive p-3 font-medium" data-testid="offer-delivery-contact-changed">
          {t("offers.delivery.contactChanged")}
        </p>
      ) : null}
      {receipt ? (
        <p className="p-3" data-testid="offer-delivery-receipt" data-status={receipt.status}>
          {t(receiptLine(receipt))}
        </p>
      ) : null}
    </div>
  );
}
