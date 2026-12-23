import { useTranslation } from "react-i18next";

import { buildUrl } from "@/lib/api-client";

import { CopyButton, Section } from "./shared";
import { CodeBlock } from "./user-content";

/** The placeholder a person replaces with their key. A full key is never written here. */
const KEY_PLACEHOLDER = "tlv_YOUR_MCP_KEY";

export function ConnectPanel() {
  const { t } = useTranslation();
  const url = buildUrl(import.meta.env.VITE_API_BASE_URL, "mcp", globalThis.location?.origin ?? "http://localhost");
  const snippet = JSON.stringify(
    { mcpServers: { veytor: { type: "http", url, headers: { Authorization: `Bearer ${KEY_PLACEHOLDER}` } } } },
    null,
    2,
  );

  return (
    <Section
      testId="mcp-connect"
      title={t("settings.mcp.connect.title")}
      description={t("settings.mcp.connect.description")}
      actions={<CopyButton value={snippet} testId="mcp-connect-copy" />}
    >
      <CodeBlock testId="mcp-connect-url" label={t("settings.mcp.connect.url")}>
        {url}
      </CodeBlock>
      <CodeBlock testId="mcp-connect-snippet" label={t("settings.mcp.connect.snippet")}>
        {snippet}
      </CodeBlock>
    </Section>
  );
}
