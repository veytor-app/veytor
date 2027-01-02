import { useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { MessagesSquare, Plus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { type MessagingAccount, messagingAccountsQueryOptions } from "@/lib/messaging";

import { AccountDialog, type AccountDialogTarget } from "./account-dialog";
import { DisableAccountDialog } from "./disable-dialog";

/** Values from the organization's data: not app copy. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/** `/settings/messaging` (spec §9 S5 AC 1): the provider accounts. Needs `messaging.manage`. */
export function MessagingPage() {
  const { t } = useTranslation();
  const accounts = useQuery(messagingAccountsQueryOptions());
  const [editing, setEditing] = useState<AccountDialogTarget>(null);
  const [disabling, setDisabling] = useState<MessagingAccount | null>(null);

  return (
    <div data-testid="page-settings-messaging" className="flex flex-col">
      <PageHeader
        title={t("nav.settingsMessaging")}
        description={t("settings.messaging.description")}
        actions={
          <Button onClick={() => setEditing("new")} data-testid="messaging-add">
            <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("settings.messaging.add")}
          </Button>
        }
      />
      {accounts.isPending ? <QueryLoading testId="messaging-loading" label={t("settings.messaging.loading")} /> : null}
      {accounts.isError ? (
        <QueryError
          error={accounts.error}
          testId="messaging-error"
          message={t("settings.messaging.loadFailed")}
          retryLabel={t("settings.messaging.retry")}
          onRetry={() => void accounts.refetch()}
        />
      ) : null}
      {accounts.isSuccess ? (
        accounts.data.length > 0 ? (
          <AccountsTable accounts={accounts.data} onEdit={setEditing} onDisable={setDisabling} />
        ) : (
          <EmptyState
            icon={MessagesSquare}
            title={t("settings.messaging.empty.title")}
            description={t("settings.messaging.empty.description")}
          />
        )
      ) : null}
      <AccountDialog target={editing} onClose={() => setEditing(null)} />
      <DisableAccountDialog account={disabling} onClose={() => setDisabling(null)} />
    </div>
  );
}

export function AccountsTable({
  accounts,
  onEdit,
  onDisable,
}: {
  accounts: MessagingAccount[];
  onEdit: (account: MessagingAccount) => void;
  onDisable: (account: MessagingAccount) => void;
}) {
  const { t } = useTranslation();

  return (
    <div className="bg-card shadow-card rounded-xl border">
      <Table data-testid="messaging-table">
        <TableHeader>
          <TableRow>
            <TableHead>{t("settings.messaging.columns.name")}</TableHead>
            <TableHead>{t("settings.messaging.columns.channel")}</TableHead>
            <TableHead>{t("settings.messaging.columns.sender")}</TableHead>
            <TableHead>{t("settings.messaging.columns.status")}</TableHead>
            <TableHead>
              <span className="sr-only">{t("settings.messaging.columns.actions")}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {accounts.map((account) => (
            <TableRow key={account.id} data-testid={`messaging-row-${account.id}`} data-status={account.status}>
              <TableCell className="max-w-56">
                <span className="block truncate font-medium" title={account.display_name} {...USER_CONTENT}>
                  {account.display_name}
                </span>
              </TableCell>
              <TableCell>{t(`settings.messaging.kinds.${account.kind}`)}</TableCell>
              <TableCell>
                <span className="tabular-nums" {...USER_CONTENT}>
                  {account.sender_id}
                </span>
              </TableCell>
              <TableCell>
                <Badge
                  variant={account.status === "active" ? "outline" : "secondary"}
                  className="font-normal"
                  data-testid="messaging-row-status"
                >
                  {t(`settings.messaging.status.${account.status}`)}
                </Badge>
              </TableCell>
              <TableCell className="text-right">
                {/* The API refuses any change to a disabled account. */}
                {account.status === "active" ? (
                  <div className="flex justify-end gap-2">
                    <Button
                      variant="outline"
                      size="xs"
                      onClick={() => onEdit(account)}
                      aria-label={t("settings.messaging.editNamed", { name: account.display_name })}
                      data-testid="messaging-edit"
                    >
                      {t("settings.messaging.edit")}
                    </Button>
                    <Button
                      variant="outline"
                      size="xs"
                      onClick={() => onDisable(account)}
                      aria-label={t("settings.messaging.disableNamed", { name: account.display_name })}
                      data-testid="messaging-disable"
                    >
                      {t("settings.messaging.disable")}
                    </Button>
                  </div>
                ) : null}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}
