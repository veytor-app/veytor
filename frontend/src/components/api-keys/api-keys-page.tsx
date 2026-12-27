import { useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { Ban, KeyRound, Plus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { useMe } from "@/lib/access";
import { type ApiKey, apiKeyStatus, apiKeysQueryOptions } from "@/lib/api-keys";
import { isTranslationKey } from "@/lib/i18n";

import { CreateApiKeyDialog } from "./create-api-key-dialog";
import { RevokeApiKeyDialog } from "./revoke-api-key-dialog";

/**
 * Values from the organization's data (key names, prefixes, unit names, dates): not app copy, so
 * the browser does not translate them and the E2E string audit skips them.
 */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

const CODE_CLASSES = "text-xs tabular-nums";

function useFormatDate(): (iso: string) => string {
  const { i18n } = useTranslation();
  const format = new Intl.DateTimeFormat(i18n.language, { dateStyle: "short" });
  return (iso) => format.format(new Date(iso));
}

/**
 * `/settings/api-keys` (spec §11 S8b AC 1): the organization's keys, newest first, with creation
 * (the full key shown once) and revocation with confirmation. Needs `api_keys.manage`.
 */
export function ApiKeysPage() {
  const { t } = useTranslation();
  const keys = useQuery(apiKeysQueryOptions());
  const [creating, setCreating] = useState(false);
  const [revoking, setRevoking] = useState<ApiKey | null>(null);

  return (
    <div data-testid="page-settings-api-keys" className="flex flex-col">
      <PageHeader
        title={t("nav.settingsApiKeys")}
        description={t("settings.apiKeys.description")}
        actions={
          <Button onClick={() => setCreating(true)} data-testid="api-keys-create-open">
            <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("settings.apiKeys.create.open")}
          </Button>
        }
      />
      {keys.isPending ? <QueryLoading testId="api-keys-loading" label={t("settings.apiKeys.loading")} /> : null}
      {keys.isError ? (
        <QueryError
          error={keys.error}
          testId="api-keys-error"
          message={t("settings.apiKeys.loadFailed")}
          retryLabel={t("settings.apiKeys.retry")}
          onRetry={() => void keys.refetch()}
        />
      ) : null}
      {keys.isSuccess ? (
        keys.data.length > 0 ? (
          <KeysTable keys={keys.data} onRevoke={setRevoking} />
        ) : (
          <EmptyState
            icon={KeyRound}
            title={t("settings.apiKeys.empty.title")}
            description={t("settings.apiKeys.empty.description")}
          />
        )
      ) : null}
      <CreateApiKeyDialog open={creating} onOpenChange={setCreating} />
      <RevokeApiKeyDialog apiKey={revoking} onClose={() => setRevoking(null)} />
    </div>
  );
}

function KeysTable({ keys, onRevoke }: { keys: ApiKey[]; onRevoke: (apiKey: ApiKey) => void }) {
  const { t } = useTranslation();

  return (
    <div className="bg-card shadow-card rounded-xl border">
      <Table data-testid="api-keys-table">
        <TableHeader>
          <TableRow>
            <TableHead>{t("settings.apiKeys.columns.name")}</TableHead>
            <TableHead>{t("settings.apiKeys.columns.grant")}</TableHead>
            <TableHead>{t("settings.apiKeys.columns.created")}</TableHead>
            <TableHead>{t("settings.apiKeys.columns.lastUsed")}</TableHead>
            <TableHead>{t("settings.apiKeys.columns.expires")}</TableHead>
            <TableHead>{t("settings.apiKeys.columns.status")}</TableHead>
            <TableHead>
              <span className="sr-only">{t("settings.apiKeys.columns.actions")}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {keys.map((apiKey) => (
            <KeyRow key={apiKey.id} apiKey={apiKey} onRevoke={onRevoke} />
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

function KeyRow({ apiKey, onRevoke }: { apiKey: ApiKey; onRevoke: (apiKey: ApiKey) => void }) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const formatDate = useFormatDate();
  const status = apiKeyStatus(apiKey, new Date());
  const roleKey = `settings.roles.roleNames.${apiKey.grant.role}`;
  const unitName =
    apiKey.grant.business_unit_id != null
      ? me?.business_units.find((unit) => unit.id === apiKey.grant.business_unit_id)?.name
      : undefined;

  return (
    <TableRow data-testid={`api-key-row-${apiKey.id}`} data-status={status}>
      <TableCell className="max-w-44">
        <span className="block truncate font-medium" data-testid="api-key-row-name" {...USER_CONTENT}>
          {apiKey.name}
        </span>
        <span
          className={`${CODE_CLASSES} text-muted-foreground block truncate`}
          data-testid="api-key-row-prefix"
          {...USER_CONTENT}
        >
          {apiKey.display_prefix}
        </span>
      </TableCell>
      <TableCell data-testid="api-key-row-grant">
        {isTranslationKey(i18n, roleKey) ? (
          <span>{t(roleKey)}</span>
        ) : (
          <span className={CODE_CLASSES} {...USER_CONTENT}>
            {apiKey.grant.role}
          </span>
        )}
        {apiKey.grant.business_unit_id != null ? (
          <span className="text-muted-foreground block max-w-40 truncate" {...USER_CONTENT}>
            {unitName ?? apiKey.grant.business_unit_id}
          </span>
        ) : null}
      </TableCell>
      <TableCell>
        <span className={CODE_CLASSES} data-testid="api-key-row-created" {...USER_CONTENT}>
          {formatDate(apiKey.created_at)}
        </span>
      </TableCell>
      <TableCell data-testid="api-key-row-last-used">
        {apiKey.last_used_at != null ? (
          <span className={CODE_CLASSES} {...USER_CONTENT}>
            {formatDate(apiKey.last_used_at)}
          </span>
        ) : (
          <span className="text-muted-foreground">{t("settings.apiKeys.neverUsed")}</span>
        )}
      </TableCell>
      <TableCell data-testid="api-key-row-expires">
        {apiKey.expires_at != null ? (
          <span className={CODE_CLASSES} {...USER_CONTENT}>
            {formatDate(apiKey.expires_at)}
          </span>
        ) : (
          <span className="text-muted-foreground">{t("settings.apiKeys.noExpiry")}</span>
        )}
      </TableCell>
      <TableCell>
        <Badge
          variant={status === "active" ? "outline" : "secondary"}
          className="font-normal"
          data-testid="api-key-row-status"
          data-status={status}
        >
          {t(`settings.apiKeys.status.${status}`)}
        </Badge>
      </TableCell>
      <TableCell className="text-right">
        {status !== "revoked" ? (
          <Button
            variant="outline"
            size="sm"
            onClick={() => onRevoke(apiKey)}
            aria-label={t("settings.apiKeys.actions.revoke", { name: apiKey.name })}
            data-testid="api-key-revoke"
          >
            <Ban size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("settings.apiKeys.revokeDialog.confirm")}
          </Button>
        ) : null}
      </TableCell>
    </TableRow>
  );
}
