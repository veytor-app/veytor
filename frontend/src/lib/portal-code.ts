import type { ApiClient } from "./api-client";
import { portalClient } from "./portal";

/** Only capabilities are safe to cache. A challenge, code or selection belongs to one form. */
export function portalCodes(client: ApiClient = portalClient) {
  return {
    capabilities: (organization_slug: string, signal: AbortSignal) =>
      client.GET("/v1/portal/capabilities", { params: { query: { organization_slug } }, signal }),
    request: (organization_slug: string, phone: string, locale: string) =>
      client.POST("/v1/portal/codes", { body: { organization_slug, phone, locale } }),
    verify: (challenge_token: string, code: string) =>
      client.POST("/v1/portal/codes/verify", { body: { challenge_token, code } }),
    select: (selection_token: string) => client.POST("/v1/portal/codes/select", { body: { selection_token } }),
    recover: (handle: string, code: string) => client.POST("/v1/portal/codes/recover", { body: { handle, code } }),
  };
}
