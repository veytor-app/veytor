import { createElement, type ReactElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { useForm } from "react-hook-form";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { FormAlert } from "@/components/forms/form-alert";
import { ApiError } from "@/lib/api-client";
import { createI18n } from "@/lib/i18n";
import { type AccountFormValues, accountFormValues, type MessagingAccount, messagingFailureKey } from "@/lib/messaging";

import { AccountFields } from "./account-form";
import { AccountsTable } from "./messaging-page";
import { OneTimePanel } from "./one-time-values";

const account: MessagingAccount = {
  id: "a1",
  kind: "whatsapp",
  adapter: "whatsapp_cloud",
  display_name: "Recruiting",
  sender_id: "111",
  provider_account_id: "222",
  templates: {},
  status: "disabled",
  webhook_url: "https://ats.example.com/hook",
  has_access_secret: true,
  has_webhook_secret: true,
  created_at: "2027-01-01T00:00:00Z",
  updated_at: "2027-01-01T00:00:00Z",
};

function Fields({ stored }: { stored: MessagingAccount | undefined }) {
  const form = useForm<AccountFormValues>({ defaultValues: accountFormValues(stored) });
  return createElement(AccountFields, { form, account: stored });
}

it.each(["en-US", "pt-BR"] as const)("renders the accounts, the write-only fields and refusals in %s", (locale) => {
  const i18n = createI18n(locale);
  const render = (element: ReactElement) => renderToStaticMarkup(createElement(I18nextProvider, { i18n }, element));

  const table = render(
    createElement(AccountsTable, { accounts: [account], onEdit: () => undefined, onDisable: () => undefined }),
  );
  expect(table).toContain(i18n.t("settings.messaging.status.disabled"));
  // A disabled account takes no change.
  expect(table).not.toContain('data-testid="messaging-edit"');
  expect(table).not.toContain('data-testid="messaging-disable"');

  const edit = render(createElement(Fields, { stored: account }));
  expect(edit).toContain(i18n.t("settings.messaging.form.keepSecret"));
  expect(edit).toContain('type="password"');

  const shown = render(
    createElement(OneTimePanel, {
      values: { kind: "sms", webhookUrl: account.webhook_url, verifyToken: null },
      onDone: () => undefined,
    }),
  );
  expect(shown).toContain(account.webhook_url);
  expect(shown).not.toContain("messaging-verify-token");

  const refusal = new ApiError({
    type: "urn:talvoro:problem:encryption-not-configured",
    title: "Encryption Not Configured",
    status: 503,
  });
  // biome-ignore lint/correctness/noChildrenProp: a `.ts` test has no JSX to nest the child in.
  const alert = createElement(FormAlert, { testId: "e", children: i18n.t(messagingFailureKey(refusal)) });
  expect(render(alert)).toContain(i18n.t("settings.messaging.errors.encryption"));
});
