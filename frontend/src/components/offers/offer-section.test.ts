import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { createI18n } from "@/lib/i18n";
import { applicationOffersQuery } from "@/lib/offers/api";
import { sessionQueryOptions } from "@/lib/session";

import { OfferSection } from "./offer-section";

it("keeps the offers on screen when reading them again fails", async () => {
  const i18n = createI18n("en-US");
  const client = new QueryClient();
  client.setQueryData(sessionQueryOptions().queryKey, {
    permissions: { business_units: { unit: ["offers.read"] } },
  } as never);
  const { queryKey } = applicationOffersQuery("unit", "application");
  client.setQueryData(queryKey, { items: [] } as never);
  await client
    .fetchQuery({ queryKey, queryFn: () => Promise.reject(new Error("offline")), retry: false, staleTime: 0 })
    .catch(() => undefined);
  const html = renderToStaticMarkup(
    createElement(
      QueryClientProvider,
      { client },
      createElement(
        I18nextProvider,
        { i18n },
        createElement(OfferSection, { unit: "unit", job: "job", applicationId: "application" }),
      ),
    ),
  );
  expect(html).toContain('data-testid="offer-load-error"');
  expect(html).toContain('data-testid="offer-empty"');
});
