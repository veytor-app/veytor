/**
 * Arranges a scenario through the API, as an owner would through the app: business units, an
 * invitation found in Mailpit, its acceptance. Each owner gets an API context of its own, so the
 * browser's session is never touched; every unsafe request carries the app's `Origin`, so the API's
 * `Origin` check runs for real.
 */
import { type APIRequestContext, type APIResponse, expect, type Page, request } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";
import type { E2eAccount } from "./accounts";
import { emailedLink, linkToken } from "./mailpit";
import { randomUUID } from "node:crypto";

/** `client_reviewer` exists only in the Enterprise Edition, in an external-client unit. */
export type UnitRole = "recruiter" | "hiring_manager" | "interviewer" | "client_reviewer";
export type OrgRole = "owner" | "admin" | "member";
export type Membership = { business_unit_id: string; role: UnitRole };

/** A user a scenario created: their sign-in values and their ID. */
export type CreatedUser = {
  id: string;
  email: string;
  displayName: string;
  password: string;
  organizationSlug: string;
};

/** The password of every user a scenario creates. Only in the E2E test database. */
export const MEMBER_PASSWORD = "e2e-member-password-0001";

/** A fresh address in the organization's test domain: one per scenario, so Mailpit finds its mail. */
export function uniqueEmail(account: E2eAccount, local: string): string {
  return `${local}-${randomUUID().slice(0, 8)}@${account.organizationSlug}.example.com`;
}

async function ok<T>(response: APIResponse, what: string, status: number): Promise<T> {
  expect(response.status(), what).toBe(status);
  const text = await response.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

export class OwnerApi {
  private constructor(
    private readonly context: APIRequestContext,
    readonly account: E2eAccount,
  ) {}

  /** Signs `account` in, in an API context of its own. */
  static async signIn(appOrigin: string, account: E2eAccount): Promise<OwnerApi> {
    const context = await request.newContext({ baseURL: appOrigin, extraHTTPHeaders: { Origin: appOrigin } });
    await ok(
      await context.post("/v1/auth/sessions", {
        data: { organization_slug: account.organizationSlug, email: account.email, password: account.password },
      }),
      "owner sign-in through the API",
      200,
    );
    return new OwnerApi(context, account);
  }

  async dispose(): Promise<void> {
    await this.context.dispose();
  }

  /** A read as the owner, in this session. */
  async read<T>(path: string): Promise<T> {
    return ok(await this.context.get(path), `GET ${path}`, 200);
  }

  /** A write as a second person: another session than the browser's. */
  async write<T>(method: "post" | "patch" | "put" | "delete", path: string, data?: unknown): Promise<T> {
    const response = await this.context[method](path, data === undefined ? {} : { data });
    expect(response.ok(), `${method.toUpperCase()} ${path} answered ${response.status()}`).toBe(true);
    const text = await response.text();
    return (text ? JSON.parse(text) : undefined) as T;
  }

  async organizationId(): Promise<string> {
    const me = await ok<components["schemas"]["Me"]>(await this.context.get("/v1/me"), "read organization", 200);
    return me.organization.id;
  }

  async readJobAudit(job: string, action: string): Promise<components["schemas"]["AuditLogList"]> {
    return ok(
      await this.context.get("/v1/audit-logs", { params: { subject_kind: "job", subject_id: job, action } }),
      "list job audit events",
      200,
    );
  }

  /** The organization's audit rows of one action. */
  async readAudit(action: string): Promise<components["schemas"]["AuditLogList"]> {
    return ok(await this.context.get("/v1/audit-logs", { params: { action } }), "list audit events", 200);
  }

  /** Creates a business unit and returns its ID. */
  async createUnit(name: string, { externalClient = false, countryCode = "BR" } = {}): Promise<string> {
    const unit = await ok<{ id: string }>(
      await this.context.post("/v1/business-units", {
        data: { name, country_code: countryCode, is_external_client: externalClient },
      }),
      "create a business unit",
      201,
    );
    return unit.id;
  }

  async setPrivacyContact(id: string, email: string): Promise<void> {
    await ok(
      await this.context.patch(`/v1/business-units/${id}`, { data: { privacy_contact_email: email } }),
      "set the privacy contact",
      200,
    );
  }

  async archiveUnit(id: string): Promise<void> {
    await ok(await this.context.post(`/v1/business-units/${id}/archive`), "archive a business unit", 200);
  }

  /** The ID of an active unit of the organization. */
  async anyUnitId(): Promise<string> {
    const { business_units: units } = await ok<{ business_units: { id: string; archived: boolean }[] }>(
      await this.context.get("/v1/business-units"),
      "list business units",
      200,
    );
    const unit = units.find(({ archived }) => !archived);
    expect(unit, "an active business unit").toBeDefined();
    return unit?.id ?? "";
  }

  async changeCandidatePhone(unit: string, id: string, phone: string | null): Promise<void> {
    const data: components["schemas"]["UpdateCandidate"] = { phone };
    await ok(
      await this.context.patch(`/v1/business-units/${unit}/candidates/${id}`, { data }),
      "change the candidate phone",
      200,
    );
  }

  async changeCandidateEmail(unit: string, id: string, email: string): Promise<void> {
    const data: components["schemas"]["UpdateCandidate"] = { email };
    await ok(
      await this.context.patch(`/v1/business-units/${unit}/candidates/${id}`, { data }),
      "change the candidate email",
      200,
    );
  }

  async deactivateUser(id: string): Promise<void> {
    await ok(await this.context.post(`/v1/users/${id}/deactivate`), "deactivate a user", 200);
  }

  async enrollCandidatePhone(unit: string, id: string): Promise<void> {
    const path = `/v1/business-units/${unit}/candidates/${id}`;
    const candidate = await ok<components["schemas"]["CandidateBody"]>(
      await this.context.get(path),
      "read the current phone revision",
      200,
    );
    const data: components["schemas"]["EnrollPhone"] = {
      phone_revision: candidate.phone_revision,
      received_on: candidate.created_at.slice(0, 10),
      received_via: "in_person",
      identity_checked: true,
      phone_checked: true,
    };
    await ok(await this.context.post(`${path}/phone-enrollment`, { data }), "enroll the candidate phone", 200);
  }

  /** Erases the candidate, which cannot be undone (consent spec §7.6). */
  async eraseCandidate(businessUnitId: string, id: string): Promise<void> {
    await ok(
      await this.context.post(`/v1/business-units/${businessUnitId}/candidates/${id}/erasure`, {
        data: { confirm: true },
      }),
      "erase the candidate",
      200,
    );
  }

  /**
   * Creates a candidate in a business unit, as a recruiter would, and returns its ID. The API then
   * emails the candidate the privacy notice with a portal link (consent spec §7.3).
   */
  async createCandidate(
    businessUnitId: string,
    candidate: {
      fullName: string;
      locale: "en-US" | "pt-BR";
      linkedinUrl?: string;
      taxId?: { kind: string; value: string };
      /** The candidate's residence, such as `US` for the one-year legal hold. */
      countryCode?: string;
    } & ({ email: string; phone?: string } | { phone: string; email?: never }),
  ): Promise<string> {
    const created = await ok<{ id: string }>(
      await this.context.post(`/v1/business-units/${businessUnitId}/candidates`, {
        data: {
          full_name: candidate.fullName,
          email: candidate.email,
          locale: candidate.locale,
          ...(candidate.phone ? { phone: candidate.phone } : {}),
          ...(candidate.linkedinUrl ? { linkedin_url: candidate.linkedinUrl } : {}),
          ...(candidate.taxId ? { tax_id: candidate.taxId } : {}),
          ...(candidate.countryCode ? { country_code: candidate.countryCode } : {}),
        },
      }),
      "create a candidate",
      201,
    );
    return created.id;
  }

  /** `PATCH` a candidate, as the candidate page does. */
  async updateCandidate(unit: string, id: string, data: components["schemas"]["UpdateCandidate"]): Promise<void> {
    await ok(
      await this.context.patch(`/v1/business-units/${unit}/candidates/${id}`, { data }),
      "change the candidate",
      200,
    );
  }

  /** Uploads a PDF resume; a signed-in user's upload is parsed. */
  async uploadResume(unit: string, id: string, pdf: Buffer): Promise<void> {
    await ok(
      await this.context.post(`/v1/business-units/${unit}/candidates/${id}/documents`, {
        multipart: { resume: { name: "resume.pdf", mimeType: "application/pdf", buffer: pdf } },
      }),
      "upload a resume",
      201,
    );
  }

  async searchTalent(
    unit: string,
    data: components["schemas"]["TalentSearchRequest"],
  ): Promise<components["schemas"]["TalentSearchResult"]> {
    return ok(
      await this.context.post(`/v1/business-units/${unit}/talent-pool/search`, { data }),
      "search the talent pool",
      200,
    );
  }

  /**
   * Answers a human review or dispute request as a person with `candidates.manage` in the unit
   * (consent spec §7.5). The answer reaches the candidate only in the portal.
   */
  async resolveReview(
    businessUnitId: string,
    requestId: string,
    resolution: { resolution: "confirmed" | "changed" | "not_applicable"; response: string },
  ): Promise<void> {
    await ok(
      await this.context.post(`/v1/business-units/${businessUnitId}/privacy-requests/${requestId}/resolve`, {
        data: resolution,
      }),
      "resolve a review request",
      200,
    );
  }

  async invite(email: string, orgRole: OrgRole, memberships: Membership[] = []): Promise<string> {
    const invitation = await ok<{ id: string }>(
      await this.context.post("/v1/invitations", { data: { email, org_role: orgRole, memberships } }),
      "invite",
      201,
    );
    return invitation.id;
  }

  /**
   * Invites a person and accepts the emailed invitation for them, in a context of its own, so the
   * new user exists and the browser is still signed in as before.
   */
  async createUser(
    local: string,
    orgRole: OrgRole,
    memberships: Membership[] = [],
    displayName = `E2E ${local}`,
  ): Promise<CreatedUser> {
    const email = uniqueEmail(this.account, local);
    await this.invite(email, orgRole, memberships);
    const link = await emailedLink(email, "accept-invitation");
    const context = await request.newContext({ baseURL: link.origin, extraHTTPHeaders: { Origin: link.origin } });
    try {
      const me = await ok<{ user: { id: string } }>(
        await context.post("/v1/invitations/accept", {
          data: { token: linkToken(link), display_name: displayName, password: MEMBER_PASSWORD },
        }),
        "accept the invitation",
        200,
      );
      return {
        id: me.user.id,
        email,
        displayName,
        password: MEMBER_PASSWORD,
        organizationSlug: this.account.organizationSlug,
      };
    } finally {
      await context.dispose();
    }
  }
}

/** Signs the browser of `page` in as `user` through the API, replacing any session it had. */
export async function signInAs(
  page: Page,
  appOrigin: string,
  user: Pick<CreatedUser, "organizationSlug" | "email" | "password">,
): Promise<void> {
  const response = await page.request.post("/v1/auth/sessions", {
    headers: { Origin: appOrigin },
    data: { organization_slug: user.organizationSlug, email: user.email, password: user.password },
  });
  expect(response.status(), "sign-in through the API").toBe(200);
}
