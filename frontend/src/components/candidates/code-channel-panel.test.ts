import { createElement } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import { expect, it } from "vitest";

import { codeChannel } from "@/lib/code-channel";
import { createI18n } from "@/lib/i18n";

import { CodeChannelPanel } from "./code-channel-panel";

it.each(["en-US", "pt-BR"] as const)("separates queued notices from daily sends in %s", (locale) => {
  const client = new QueryClient();
  const i18n = createI18n(locale);
  const unused = { sent: 0, allowance: 10 };
  function render(fields: Record<string, unknown>) {
    client.setQueryData<unknown>(codeChannel.queryKey, {
      day: "2026-12-20",
      channel_configured: true,
      daily_ceiling: 40,
      today_ceiling: 40,
      phone_form: true,
      phone_sign_in: true,
      lanes: { public: unused, confirm: unused, recovery: unused, notice: { sent: 3, allowance: 10 } },
      ...fields,
    });
    return renderToStaticMarkup(
      createElement(
        QueryClientProvider,
        { client },
        createElement(I18nextProvider, { i18n }, createElement(CodeChannelPanel)),
      ),
    );
  }
  for (const total of [17, 0]) {
    const html = render({ deferred_privacy_notices: total });
    expect(html).toContain(i18n.t("privacy.channel.deferred"));
    expect(html).toContain(i18n.t("privacy.channel.usage", { sent: 3, allowance: 10 }));
    expect(html).toContain(`>${i18n.t("privacy.channel.pendingTotal", { total })}</span></dd>`);
  }
  for (const fields of [
    {},
    { deferred_privacy_notices: -1 },
    { deferred_privacy_notices: null },
    { deferred_privacy_notices: 0.5 },
    { deferred_privacy_notices: "0" },
  ]) {
    expect(render(fields)).toContain(i18n.t("privacy.channel.unavailable"));
  }
});
