import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it, vi } from "vitest";

import { ApiError, apiClient } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";
import { applicationOffersQuery } from "@/lib/offers/api";
import { sessionQueryOptions } from "@/lib/session";

import { OfferSection } from "./offer-section";

// The `403` page links home, which needs a router this render does not have.
vi.mock("@/components/shell/forbidden-page", () => ({ ForbiddenContent: () => null }));

/** The section as it renders after offers were read once and each later read failed with the next error. */
async function renderAfterFailedRefetches(...errors: Error[]) {
  const i18n = createI18n("en-US");
  const client = new QueryClient();
  client.setQueryData(sessionQueryOptions().queryKey, {
    permissions: { business_units: { unit: ["offers.read"] } },
  } as never);
  const query = applicationOffersQuery("unit", "application");
  client.setQueryData(query.queryKey, { items: [] } as never);
  const read = vi.spyOn(apiClient, "GET");
  for (const error of errors) {
    read.mockRejectedValueOnce(error);
    await client.fetchQuery({ ...query, retry: false, staleTime: 0 }).catch(() => undefined);
  }
  read.mockRestore();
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
  const html = await renderAfterFailedRefetches(error);
  expect(html).toContain('data-testid="offer-load-error"');
  expect(html).toContain('data-testid="offer-empty"');
});

it.each([401, 403, 404])("removes the offers after a %i refusal", async (status) => {
  const html = await renderAfterFailedRefetches(problem(status));
  expect(html).not.toContain('data-testid="offer-empty"');
});

it.each([
  ["a network failure", new Error("offline")],
  ["a server failure", problem(500)],
])("does not bring refused offers back after %s", async (_name, error) => {
  const html = await renderAfterFailedRefetches(problem(403), error);
  expect(html).not.toContain('data-testid="offer-empty"');
});
