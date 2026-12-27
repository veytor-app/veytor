import { useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { Ban, KeyRound, Plus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { apiKeyStatus } from "@/lib/api-keys";
import {
  type McpKey,
  myMcpKeysQueryOptions,
  organizationMcpKeysQueryOptions,
  revokeMyMcpKey,
  revokeOrganizationMcpKey,
} from "@/lib/mcp-keys";

import { ConfirmAction, type ConfirmRequest } from "./confirm-action";
import { CreateMcpKeyDialog } from "./create-key-dialog";
import { ErrorText, Section } from "./shared";
import { CODE_CLASSES, USER_CONTENT } from "./user-content";

export function MyKeysSection() {
  const { t } = useTranslation();
  const keys = useQuery(myMcpKeysQueryOptions());
  const [creating, setCreating] = useState(false);
  const [abandoned, setAbandoned] = useState(false);

  return (
    <Section
      testId="mcp-keys"
      title={t("settings.mcp.keys.title")}
      description={t("settings.mcp.keys.description")}
      actions={
        <Button
          onClick={() => {
            setAbandoned(false);
            setCreating(true);
          }}
          data-testid="mcp-key-create-open"
        >
          <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.mcp.keys.form.title")}
        </Button>
      }
    >
      {abandoned ? (
        <ErrorText testId="mcp-key-unknown-outcome">{t("settings.mcp.keys.errors.closedBeforeAnswer")}</ErrorText>
      ) : null}
      {keys.isPending ? <QueryLoading testId="mcp-keys-loading" label={t("settings.mcp.loading")} /> : null}
      {keys.isError ? (
        <QueryError
          error={keys.error}
          testId="mcp-keys-error"
          message={t("settings.mcp.keys.loadFailed")}
          retryLabel={t("settings.mcp.retry")}
          onRetry={() => void keys.refetch()}
        />
      ) : null}
      {keys.isSuccess ? (
        keys.data.length > 0 ? (
          <KeysTable testId="mcp-keys-table" keys={keys.data} revoke={revokeMyMcpKey} />
        ) : (
          <EmptyState
            icon={KeyRound}
            title={t("settings.mcp.keys.empty.title")}
            description={t("settings.mcp.keys.empty.description")}
          />
        )
      ) : null}
      <CreateMcpKeyDialog open={creating} onClose={() => setCreating(false)} onAbandon={() => setAbandoned(true)} />
    </Section>
  );
}

/** Every MCP key of the organization, for `api_keys.manage`. */
export function OrganizationKeysSection() {
  const { t } = useTranslation();
  const keys = useQuery(organizationMcpKeysQueryOptions());

  return (
    <Section testId="mcp-all-keys" title={t("settings.mcp.allKeys.title")}>
      {keys.isPending ? <QueryLoading testId="mcp-all-keys-loading" label={t("settings.mcp.loading")} /> : null}
      {keys.isError ? (
        <QueryError
          error={keys.error}
          testId="mcp-all-keys-error"
          message={t("settings.mcp.keys.loadFailed")}
          retryLabel={t("settings.mcp.retry")}
          onRetry={() => void keys.refetch()}
        />
      ) : null}
      {keys.isSuccess ? (
        keys.data.length > 0 ? (
          <KeysTable testId="mcp-all-keys-table" keys={keys.data} revoke={revokeOrganizationMcpKey} />
        ) : (
          <p className="text-muted-foreground text-sm">{t("settings.mcp.allKeys.empty")}</p>
        )
      ) : null}
    </Section>
  );
}

type Row = McpKey & { user?: { display_name: string } };

function KeysTable({ testId, keys, revoke }: { testId: string; keys: Row[]; revoke: typeof revokeMyMcpKey }) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const format = new Intl.DateTimeFormat(i18n.language, { dateStyle: "short" });
  const date = (iso: string) => (
    <span className={CODE_CLASSES} {...USER_CONTENT}>
      {format.format(new Date(iso))}
    </span>
  );
  const showUser = keys.some((key) => key.user);

  return (
    <div className="bg-card overflow-x-auto shadow-card rounded-xl border">
      <Table data-testid={testId}>
        <TableHeader>
          <TableRow>
            <TableHead>{t("settings.mcp.keys.columns.name")}</TableHead>
            {showUser ? <TableHead>{t("settings.mcp.keys.columns.user")}</TableHead> : null}
            <TableHead>{t("settings.mcp.keys.columns.created")}</TableHead>
            <TableHead>{t("settings.mcp.keys.columns.lastUsed")}</TableHead>
            <TableHead>{t("settings.mcp.keys.columns.expires")}</TableHead>
            <TableHead>{t("settings.mcp.keys.columns.status")}</TableHead>
            <TableHead>
              <span className="sr-only">{t("settings.mcp.keys.columns.actions")}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {keys.map((key) => {
            const status = apiKeyStatus(key, new Date());
            return (
              <TableRow key={key.id} data-testid="mcp-key-row" data-status={status}>
                <TableCell className="max-w-44">
                  <span className="block truncate font-medium" {...USER_CONTENT}>
                    {key.name}
                  </span>
                  <span
                    className={`${CODE_CLASSES} text-muted-foreground block truncate`}
                    data-testid="mcp-key-row-prefix"
                    {...USER_CONTENT}
                  >
                    {key.display_prefix}
                  </span>
                </TableCell>
                {showUser ? (
                  <TableCell className="max-w-40 truncate" {...USER_CONTENT}>
                    {key.user?.display_name}
                  </TableCell>
                ) : null}
                <TableCell>{date(key.created_at)}</TableCell>
                <TableCell>
                  {key.last_used_at ? (
                    date(key.last_used_at)
                  ) : (
                    <span className="text-muted-foreground">{t("settings.mcp.keys.neverUsed")}</span>
                  )}
                </TableCell>
                <TableCell>{date(key.expires_at)}</TableCell>
                <TableCell>
                  <Badge variant={status === "active" ? "outline" : "secondary"} className="font-normal">
                    {t(`settings.mcp.keys.status.${status}`)}
                  </Badge>
                </TableCell>
                <TableCell className="text-right">
                  {status === "active" ? (
                    <Button
                      variant="outline"
                      size="sm"
                      data-testid="mcp-key-revoke"
                      aria-label={t("settings.mcp.keys.revoke.label", { name: key.name })}
                      onClick={() =>
                        setConfirm({
                          testId: "mcp-key-revoke-dialog",
                          title: t("settings.mcp.keys.revoke.title", { name: key.name }),
                          description: t("settings.mcp.keys.revoke.description"),
                          confirm: t("settings.mcp.keys.revoke.confirm"),
                          destructive: true,
                          run: () => revoke(queryClient, key.id),
                          errorMessage: () => t("settings.mcp.errors.failed"),
                        })
                      }
                    >
                      <Ban size={16} strokeWidth={1.75} aria-hidden="true" />
                      {t("settings.mcp.keys.revoke.confirm")}
                    </Button>
                  ) : null}
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
      <ConfirmAction request={confirm} onClose={() => setConfirm(null)} />
    </div>
  );
}
