/**
 * Candidates and their privacy requests in E2E scenarios (consent, privacy, and AI audit spec §7.1,
 * §7.5, §9 S9): the candidates list requests a page sends, and the candidate's own side of a
 * review request through the privacy portal API, with a portal session redeemed from the emailed
 * link. Every unsafe request carries the app's `Origin`, so the API's `Origin` check runs for real.
 */

import { type APIRequestContext, type BrowserContext, expect, request } from "@playwright/test";

import type { PageMonitor } from "./audits";
import { testClientAddress } from "./client-address";
import { linkToken } from "./mailpit";
import type { PortalMe } from "./portal";
import { requestsOfOwnUnits } from "./unit-reads";

/** `GET /v1/business-units/{id}/candidates?limit=100`, each page of it. */
const CANDIDATES_LIST = /^candidates\?limit=100(?:&cursor=[^&]+)?$/;

/**
 * The candidates list requests the page has sent so far: `/candidates` lists the active business
 * unit's candidates, so a scenario that opens it declares these calls to the API request audit
 * (AC-G6), whichever of the user's units is active.
 */
export function candidatesListRequests(monitor: PageMonitor): string[] {
  return requestsOfOwnUnits(monitor, [CANDIDATES_LIST]);
}

/** What the portal answers about one request of the signed-in candidate. */
export type PortalRequestDetail = {
  id: string;
  kind: string;
  status: string;
  resolution: string | null;
  response: string | null;
};

/**
 * The candidate's side of the privacy portal API: in the candidate's browser, with the portal
 * session it holds, or in an API context of its own with a client address of its own, signed in
 * with an emailed link (a link works once).
 */
export class CandidatePortalApi {
  private constructor(
    private readonly context: APIRequestContext,
    private readonly headers: Record<string, string>,
    private readonly owned: boolean,
  ) {}

  /** The portal session the candidate's browser already holds: its cookie jar, shared. */
  static ofBrowser(browserContext: BrowserContext, appOrigin: string): CandidatePortalApi {
    return new CandidatePortalApi(browserContext.request, { Origin: appOrigin }, false);
  }

  /** Opens a portal session with the token of an emailed portal link. */
  static async signIn(appOrigin: string, link: URL): Promise<CandidatePortalApi> {
    const context = await request.newContext({
      baseURL: appOrigin,
      extraHTTPHeaders: { Origin: appOrigin, "x-forwarded-for": testClientAddress() },
    });
    const response = await context.post("/v1/portal/sessions", { data: { token: linkToken(link) } });
    expect(response.status(), "portal sign-in with the emailed link").toBe(200);
    return new CandidatePortalApi(context, {}, true);
  }

  /** Ends an API context this class opened; a browser's stays open with its browser. */
  async dispose(): Promise<void> {
    if (this.owned) {
      await this.context.dispose();
    }
  }

  /** `PUT /v1/portal/consents/{purpose}`: decides on the notice the portal shows. */
  async decideConsent(
    purpose: "ai_scoring" | "talent_pool" | "interview_recording",
    action: "grant" | "withdraw",
  ): Promise<void> {
    const overview = await this.context.get("/v1/portal/me", { headers: this.headers });
    expect(overview.status(), "portal overview").toBe(200);
    const { session_reference, notices } = (await overview.json()) as PortalMe;
    const response = await this.context.put(`/v1/portal/consents/${purpose}`, {
      headers: this.headers,
      data: {
        action,
        notice_version: notices[purpose].version,
        notice_sha256: notices[purpose].sha256,
        session_reference,
      },
    });
    expect(response.status(), `${action} ${purpose}`).toBe(200);
  }

  /** `POST /v1/portal/requests`: a human review or a dispute, with the candidate's message. */
  async requestReview(kind: "human_review" | "dispute", message: string): Promise<string> {
    const overview = await this.context.get("/v1/portal/me", { headers: this.headers });
    expect(overview.status(), "portal overview").toBe(200);
    const { session_reference } = (await overview.json()) as { session_reference: string };
    const response = await this.context.post("/v1/portal/requests", {
      headers: this.headers,
      data: { kind, message, session_reference },
    });
    expect(response.status(), `portal ${kind} request`).toBe(201);
    return ((await response.json()) as { id: string }).id;
  }

  /** `GET /v1/portal/requests/{id}`: the request, with the answer once staff resolved it. */
  async readRequest(id: string): Promise<PortalRequestDetail> {
    const response = await this.context.get(`/v1/portal/requests/${id}`, { headers: this.headers });
    expect(response.status(), "portal request detail").toBe(200);
    return (await response.json()) as PortalRequestDetail;
  }
}
