import { expect, it, vi } from "vitest";

import { createApiClient } from "./api-client";
import { portalCodes } from "./portal-code";

it("requests the selected locale and keeps each proof in its own request body", async () => {
  const requests: Request[] = [];
  const fetcher = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    requests.push(new Request(input, init));
    return Response.json({ challenge_token: "challenge" });
  });
  const codes = portalCodes(createApiClient({ baseUrl: "https://portal.example", fetch: fetcher }));
  const { challenge_token } = await codes.request("north", "+15550102345", "pt-BR");
  await codes.verify(challenge_token, "012345");
  await codes.select("choice");
  await codes.recover("private-handle", "000001");
  expect(requests.map((r) => r.url)).toEqual(
    ["", "/verify", "/select", "/recover"].map((path) => `https://portal.example/v1/portal/codes${path}`),
  );
  expect(await Promise.all(requests.map((r) => r.json()))).toEqual([
    { organization_slug: "north", phone: "+15550102345", locale: "pt-BR" },
    { challenge_token: "challenge", code: "012345" },
    { selection_token: "choice" },
    { handle: "private-handle", code: "000001" },
  ]);
});
