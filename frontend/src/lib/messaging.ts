/**
 * The organization's messaging accounts (async messaging screening spec §7.3), through the generated
 * client. Access tokens and app secrets are write-only: they are sent, never read back. The verify
 * token is returned only by create: it is handed to the caller's callback and never enters the query
 * or mutation cache, the URL, or browser storage.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, apiClient, isApiError, isWriteOutcomeUnknown } from "./api-client";
import type { components } from "./api-types.gen";
import { changedMembers } from "./changed-members";
import { ENCRYPTION_NOT_CONFIGURED_TYPE } from "./llm-credentials";
import { isNotSent } from "./not-sent";

export type MessagingAccount = components["schemas"]["MessagingAccount"];
export type MessagingTemplates = components["schemas"]["MessagingTemplates"];
export type MessagingAccountKind = components["schemas"]["MessagingAccountKind"];
export type CreateMessagingAccount = components["schemas"]["CreateMessagingAccount"];
export type UpdateMessagingAccount = components["schemas"]["UpdateMessagingAccount"];

export const MESSAGING_ACCOUNTS_QUERY_KEY = ["messaging-accounts"] as const;

export const ACCOUNT_KINDS: readonly MessagingAccountKind[] = ["whatsapp", "sms"];
export const MAX_DISPLAY_NAME_CHARS = 80;
export const MAX_SECRET_CHARS = 4096;

/** The templates this page edits. The account's other templates are sent back as they are. */
export const EDITED_TEMPLATES = ["opening", "resume"] as const;
export type EditedTemplate = (typeof EDITED_TEMPLATES)[number];

export type AccountFormValues = {
  kind: MessagingAccountKind;
  display_name: string;
  sender_id: string;
  provider_account_id: string;
  access_secret: string;
  webhook_secret: string;
  templates: Record<EditedTemplate, { name: string; en_us: string; pt_br: string }>;
};

export type AccountField =
  | "display_name"
  | "sender_id"
  | "provider_account_id"
  | "access_secret"
  | "webhook_secret"
  | `templates.${EditedTemplate}.${"name" | "en_us" | "pt_br"}`;

/** Where a server validation pointer lands on the form. */
export const ACCOUNT_POINTERS: Readonly<Record<string, AccountField>> = {
  "/display_name": "display_name",
  "/sender_id": "sender_id",
  "/provider_account_id": "provider_account_id",
  "/access_secret": "access_secret",
  "/webhook_secret": "webhook_secret",
  ...Object.fromEntries(
    EDITED_TEMPLATES.flatMap((set) => [
      [`/templates/${set}/name`, `templates.${set}.name`],
      [`/templates/${set}/languages/en-US`, `templates.${set}.en_us`],
      [`/templates/${set}/languages/pt-BR`, `templates.${set}.pt_br`],
    ]),
  ),
};

/** The form for a stored account, or an empty one. Secrets always start empty. */
export function accountFormValues(account?: MessagingAccount): AccountFormValues {
  const set = (name: EditedTemplate) => {
    const stored = account?.templates[name];
    return {
      name: stored?.name ?? "",
      en_us: stored?.languages["en-US"] ?? "",
      pt_br: stored?.languages["pt-BR"] ?? "",
    };
  };
  return {
    kind: account?.kind ?? "whatsapp",
    display_name: account?.display_name ?? "",
    sender_id: account?.sender_id ?? "",
    provider_account_id: account?.provider_account_id ?? "",
    access_secret: "",
    webhook_secret: "",
    templates: { opening: set("opening"), resume: set("resume") },
  };
}

/**
 * The whole template set to send: the stored entries, with the edited ones replaced. A set whose
 * three fields are empty is left out, which removes it.
 */
export function templateSet(values: AccountFormValues, stored: MessagingTemplates = {}): MessagingTemplates {
  const next: MessagingTemplates = { ...stored };
  for (const key of EDITED_TEMPLATES) {
    const { name, en_us, pt_br } = values.templates[key];
    const set = { name: name.trim(), languages: { "en-US": en_us.trim(), "pt-BR": pt_br.trim() } };
    if (set.name || set.languages["en-US"] || set.languages["pt-BR"]) {
      next[key] = set;
    } else {
      delete next[key];
    }
  }
  return next;
}

export function createAccountBody(values: AccountFormValues): CreateMessagingAccount {
  const body: CreateMessagingAccount = {
    kind: values.kind,
    display_name: values.display_name.trim(),
    sender_id: values.sender_id.trim(),
    provider_account_id: values.provider_account_id.trim(),
    access_secret: values.access_secret.trim(),
  };
  if (values.kind === "whatsapp") {
    body.webhook_secret = values.webhook_secret.trim();
    const templates = templateSet(values);
    if (Object.keys(templates).length > 0) body.templates = templates;
  }
  return body;
}

/**
 * Only what the person changed since the record the edit started from (ADR 0022 §1). The templates
 * are one member, sent whole. A secret left empty is not sent, so the stored one stays.
 */
export function updateAccountBody(account: MessagingAccount, values: AccountFormValues): UpdateMessagingAccount {
  const comparable = (form: AccountFormValues) => ({
    display_name: form.display_name.trim(),
    sender_id: form.sender_id.trim(),
    provider_account_id: form.provider_account_id.trim(),
    ...(account.kind === "whatsapp" ? { templates: templateSet(form, account.templates) } : {}),
  });
  const body: UpdateMessagingAccount = changedMembers(comparable(accountFormValues(account)), comparable(values));
  if (values.access_secret.trim()) body.access_secret = values.access_secret.trim();
  if (account.kind === "whatsapp" && values.webhook_secret.trim()) body.webhook_secret = values.webhook_secret.trim();
  return body;
}

export function messagingAccountsQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: MESSAGING_ACCOUNTS_QUERY_KEY,
    queryFn: async ({ signal }): Promise<MessagingAccount[]> =>
      (await client.GET("/v1/messaging/accounts", { signal })).items,
  });
}

function refresh(queryClient: QueryClient) {
  void queryClient.invalidateQueries({ queryKey: MESSAGING_ACCOUNTS_QUERY_KEY }).catch(() => undefined);
}

/** The values shown once, right after creation. */
export type OneTimeValues = { kind: MessagingAccountKind; webhookUrl: string; verifyToken: string | null };

/**
 * Creates an account. The verify token goes to `onCreated` only and this resolves with nothing, so
 * no cache ever holds it.
 */
export async function createMessagingAccount(
  queryClient: QueryClient,
  body: CreateMessagingAccount,
  onCreated: (values: OneTimeValues) => void,
  client: ApiClient = apiClient,
): Promise<void> {
  try {
    const created = await client.POST("/v1/messaging/accounts", { body });
    onCreated({ kind: created.kind, webhookUrl: created.webhook_url, verifyToken: created.verify_token ?? null });
  } finally {
    refresh(queryClient);
  }
}

export async function updateMessagingAccount(
  queryClient: QueryClient,
  accountId: string,
  body: UpdateMessagingAccount,
  client: ApiClient = apiClient,
): Promise<void> {
  try {
    await client.PATCH("/v1/messaging/accounts/{account_id}", { params: { path: { account_id: accountId } }, body });
  } finally {
    refresh(queryClient);
  }
}

export async function disableMessagingAccount(
  queryClient: QueryClient,
  accountId: string,
  client: ApiClient = apiClient,
): Promise<void> {
  try {
    await client.POST("/v1/messaging/accounts/{account_id}/disable", {
      params: { path: { account_id: accountId } },
    });
  } finally {
    refresh(queryClient);
  }
}

/** The message for a refused or failed write, as a translation key. */
export function messagingFailureKey(error: unknown, write: "create" | "change" = "change") {
  if (isNotSent(error)) return "errors.notSent" as const;
  if (isApiError(error)) {
    // Before the unknown-outcome check: this 503 says that nothing was stored.
    if (error.type === ENCRYPTION_NOT_CONFIGURED_TYPE) return "settings.messaging.errors.encryption" as const;
    if (error.status === 403) return "settings.messaging.errors.forbidden" as const;
    if (error.status === 404) return "settings.messaging.errors.notFound" as const;
    if (error.status === 409) {
      // Only a create can meet another active account; a change meets this account's new state.
      return write === "create"
        ? ("settings.messaging.errors.activeExists" as const)
        : ("settings.messaging.errors.changed" as const);
    }
    if (error.status === 422) return "settings.messaging.errors.invalid" as const;
  }
  if (isWriteOutcomeUnknown(error)) return "settings.messaging.errors.unconfirmed" as const;
  return "settings.messaging.errors.failed" as const;
}
