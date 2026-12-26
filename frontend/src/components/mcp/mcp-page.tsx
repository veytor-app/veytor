import { useTranslation } from "react-i18next";

import { PageHeader } from "@/components/shell/page-header";
import { hasOrgPermission, useMe } from "@/lib/access";

import { ConnectPanel } from "./connect-panel";
import { DecisionsSection } from "./decisions-section";
import { MyKeysSection, OrganizationKeysSection } from "./keys-section";
import { Playground } from "./playground";
import { WebhooksSection } from "./webhooks-section";

/**
 * `/settings/mcp-and-webhooks` (MCP server and webhooks spec §9 S5). Each section is shown only
 * with its permission.
 */
export function McpPage() {
  const { t } = useTranslation();
  const me = useMe();
  const ownKeys = hasOrgPermission(me, "mcp_keys.manage_own");

  return (
    <div data-testid="page-settings-mcp" className="flex flex-col gap-6">
      <div className="-mb-6">
        <PageHeader title={t("nav.settingsMcp")} description={t("settings.mcp.description")} />
      </div>
      {ownKeys ? (
        <>
          <MyKeysSection />
          {hasOrgPermission(me, "api_keys.manage") ? <OrganizationKeysSection /> : null}
          <ConnectPanel />
          <Playground />
          <DecisionsSection />
        </>
      ) : null}
      {hasOrgPermission(me, "webhooks.manage") ? <WebhooksSection /> : null}
    </div>
  );
}
