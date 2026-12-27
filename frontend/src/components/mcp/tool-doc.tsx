import { useTranslation } from "react-i18next";

import { isTranslationKey } from "@/lib/i18n";

import { USER_CONTENT } from "./user-content";

/**
 * What a tool or an argument does, in the interface language. The server's text stays English,
 * because AI clients read it; it shows here only for what the page has no translation of.
 */
export function ToolDoc({ tool, argument, fallback }: { tool: string; argument?: string; fallback: string }) {
  const { t, i18n } = useTranslation();
  const member = argument === undefined ? "description" : `args.${argument}`;
  const key = `settings.mcp.playground.toolDocs.${tool}.${member}`;
  return isTranslationKey(i18n, key) ? <span>{t(key)}</span> : <span {...USER_CONTENT}>{fallback}</span>;
}
