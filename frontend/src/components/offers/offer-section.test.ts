import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it, vi } from "vitest";

import { ApiError } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";
import { applicationOffersQuery } from "@/lib/offers/api";
import { sessionQueryOptions } from "@/lib/session";

import { OfferSection } from "./offer-section";

// The `403` page links home, which needs a router this render does not have.
vi.mock("@/components/shell/forbidden-page", () => ({ ForbiddenContent: () => null }));

/** The section as it renders after offers were read once and reading them again failed with `error`. */
async function renderAfterFailedRefetch(error: Error) {
  const i18n = createI18n("en-US");
  const client = new QueryClient();
  client.setQueryData(sessionQueryOptions().queryKey, {
    permissions: { business_units: { unit: ["offers.read"] } },
  } as never);
  const { queryKey } = applicationOffersQuery("unit", "application");
  client.setQueryData(queryKey, { items: [] } as never);
  await client
    .fetchQuery({ queryKey, queryFn: () => Promise.reject(error), retry: false, staleTime: 0 })
    .catch(() => undefined);
  return renderToStaticMarkup(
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
}

const problem = (status: number) => new ApiError({ type: "about:blank", title: "Problem", status });

it.each([
  ["a network failure", new Error("offline")],
  ["a server failure", problem(500)],
])("keeps the offers on screen after %s", async (_name, error) => {
  const html = await renderAfterFailedRefetch(error);
  expect(html).toContain('data-testid="offer-load-error"');
  expect(html).toContain('data-testid="offer-empty"');
});

it.each([401, 403, 404])("removes the offers after a %i refusal", async (status) => {
  const html = await renderAfterFailedRefetch(problem(status));
  expect(html).not.toContain('data-testid="offer-empty"');
});
