import { createElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { createI18n } from "@/lib/i18n";
import type { Offer } from "@/lib/offers/api";

import { OfferDeliveries } from "./offer-delivery";

// The API keeps `changed_since_submission` true after a send to the new address, whose link works.
it("asks for a new link only if none was made since the contact changed", () => {
  const offer = {
    status: "sent_to_candidate",
    link_delivery: "email",
    deliveries: [{ kind: "offer_sent", status: "sent", skip_reason: null }],
    recipient: { changed_since_submission: true },
  } as unknown as Offer;
  const html = renderToStaticMarkup(
    createElement(I18nextProvider, { i18n: createI18n("en-US") }, createElement(OfferDeliveries, { offer })),
  );
  expect(html).toContain('data-testid="offer-delivery-contact-changed"');
  expect(html).toContain("If you have not resent or shared the offer since the change, do it now.");
});
