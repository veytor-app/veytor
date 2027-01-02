import { QueryClient } from "@tanstack/react-query";

import { describe, expect, it } from "vitest";

import { canAccess } from "./access";
import { type ApiClient, ApiError } from "./api-client";
import {
  ACCOUNT_POINTERS,
  accountFormValues,
  createAccountBody,
  createMessagingAccount,
  type MessagingAccount,
  messagingFailureKey,
  updateAccountBody,
} from "./messaging";

const set = (name: string) => ({ name, languages: { "en-US": "en_US", "pt-BR": "pt_BR" } });

const account: MessagingAccount = {
  id: "a1",
  kind: "whatsapp",
  adapter: "whatsapp_cloud",
  display_name: "Recruiting",
  sender_id: "111",
  provider_account_id: "222",
  templates: { opening: set("opening_v1"), resume: set("resume_v1"), interview_reminder: set("reminder_v1") },
  status: "active",
  webhook_url: "https://ats.example.com/v1/webhooks/messaging/whatsapp_cloud/a1",
  has_access_secret: true,
  has_webhook_secret: true,
  created_at: "2027-01-01T00:00:00Z",
  updated_at: "2027-01-01T00:00:00Z",
};

const refusal = (status: number, type: string) =>
  new ApiError({ type: `urn:talvoro:problem:${type}`, title: type, status });

describe("account updates", () => {
  it("sends nothing when nothing changed, and never an empty secret", () => {
    expect(updateAccountBody(account, accountFormValues(account))).toEqual({});
  });

  it("sends a new display name alone, so the stored templates stay", () => {
    const values = { ...accountFormValues(account), display_name: "Hiring" };
    expect(updateAccountBody(account, values)).toEqual({ display_name: "Hiring" });
  });

  it("sends the whole template set when one template changes, unshown entries included", () => {
    const values = accountFormValues(account);
    values.templates.opening.name = "opening_v2";
    expect(updateAccountBody(account, values)).toEqual({
      templates: { ...account.templates, opening: set("opening_v2") },
    });
  });

  it("removes a template whose fields are all empty and keeps the others", () => {
    const values = accountFormValues(account);
    values.templates.resume = { name: "", en_us: "", pt_br: "" };
    expect(updateAccountBody(account, values).templates).toEqual({
      opening: set("opening_v1"),
      interview_reminder: set("reminder_v1"),
    });
  });

  it("sends a secret only when one was typed", () => {
    const values = { ...accountFormValues(account), access_secret: " token " };
    expect(updateAccountBody(account, values)).toEqual({ access_secret: "token" });
  });

  it("sends an SMS account without an app secret or templates", () => {
    const body = createAccountBody({ ...accountFormValues(), kind: "sms", webhook_secret: "x" });
    expect(body).not.toHaveProperty("webhook_secret");
    expect(body).not.toHaveProperty("templates");
  });
});

it("keeps the verify token out of every cache", async () => {
  const queryClient = new QueryClient();
  const client = {
    POST: async () => ({ ...account, verify_token: "one-time-token" }),
  } as unknown as ApiClient;
  const shown: unknown[] = [];
  const result = await createMessagingAccount(
    queryClient,
    createAccountBody(accountFormValues()),
    (values) => shown.push(values),
    client,
  );
  expect(result).toBeUndefined();
  expect(shown).toEqual([{ kind: "whatsapp", webhookUrl: account.webhook_url, verifyToken: "one-time-token" }]);
  expect(
    JSON.stringify(
      queryClient
        .getQueryCache()
        .getAll()
        .map((query) => query.state.data),
    ),
  ).not.toContain("one-time-token");
});

it("maps each refusal to its own message", () => {
  expect(messagingFailureKey(refusal(403, "forbidden"))).toBe("settings.messaging.errors.forbidden");
  expect(messagingFailureKey(refusal(409, "conflict"), "create")).toBe("settings.messaging.errors.activeExists");
  expect(messagingFailureKey(refusal(409, "conflict"), "change")).toBe("settings.messaging.errors.changed");
  expect(messagingFailureKey(refusal(422, "validation-failed"))).toBe("settings.messaging.errors.invalid");
  expect(messagingFailureKey(refusal(503, "encryption-not-configured"))).toBe("settings.messaging.errors.encryption");
  expect(messagingFailureKey(refusal(500, "internal"))).toBe("settings.messaging.errors.unconfirmed");
});

it("maps template pointers to their fields", () => {
  expect(ACCOUNT_POINTERS["/templates/opening/languages/pt-BR"]).toBe("templates.opening.pt_br");
});

it("opens the page for messaging.manage only", () => {
  const me = (organization: string[]) =>
    ({ permissions: { organization, business_units: {} } }) as unknown as Parameters<typeof canAccess>[0];
  const access = { org: "messaging.manage" } as const;
  expect(canAccess(me(["messaging.manage"]), null, access)).toBe(true);
  expect(canAccess(me(["users.read"]), null, access)).toBe(false);
});
