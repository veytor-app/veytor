import { afterEach, expect, it, vi } from "vitest";

import { emailedAssessmentLink } from "../e2e/support/mailpit";

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

it("selects distinct assessment invitations in delivery order across privacy notices and retries", async () => {
  const recipient = "alex@example.test";
  const technical = "https://example.test/assessments/open#token=technical";
  const disc = "https://example.test/assessments/open#token=disc";
  const inbox = [technical, "https://example.test/privacy/team/open#token=notice"];
  vi.stubEnv("MAILPIT_HTTP_PORT", "8025");
  vi.stubGlobal("fetch", async (url: string) => {
    const { pathname, searchParams } = new URL(url);
    if (pathname.endsWith("/search")) {
      expect(searchParams.get("query")).toBe(`to:"${recipient}"`);
      return Response.json({ messages: inbox.map((_, ID) => ({ ID })).reverse() });
    }
    const index = Number(pathname.split("/").pop());
    // Deliver DISC only after the duplicate has been read in the previous search.
    if (index === 2 && inbox.length === 3) inbox.push(disc);
    return Response.json({ Text: inbox[index] });
  });

  expect((await emailedAssessmentLink(recipient, 1)).href).toBe(technical);
  inbox.push(technical);
  expect((await emailedAssessmentLink(recipient, 2)).href).toBe(disc);
});
