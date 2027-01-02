import { useState } from "react";

import { Check, Copy } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import type { OneTimeValues } from "@/lib/messaging";

/** A value from the API, not from a locale bundle: the string audit skips it. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

function CopyField({ id, label, value }: { id: string; label: string; value: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const Icon = copied ? Check : Copy;
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
    } catch {
      // The read-only field stays selectable, so the value can still be copied by hand.
    }
  };

  return (
    <div className="flex flex-col gap-2">
      <Label htmlFor={id}>{label}</Label>
      <div className="flex gap-2">
        <Input id={id} data-testid={id} readOnly value={value} className="font-mono" {...USER_CONTENT} />
        <Button type="button" variant="outline" onClick={() => void copy()} data-testid={`${id}-copy`}>
          <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
          {copied ? t("settings.messaging.created.copied") : t("settings.messaging.created.copy")}
        </Button>
      </div>
    </div>
  );
}

/** The webhook URL and, for WhatsApp, the verify token: shown once, right after creation. */
export function OneTimePanel({ values, onDone }: { values: OneTimeValues; onDone: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-col gap-4 px-6 pb-6" data-testid="messaging-created">
      <CopyField
        id="messaging-webhook-url"
        label={t("settings.messaging.created.webhookUrl")}
        value={values.webhookUrl}
      />
      {values.verifyToken === null ? null : (
        <CopyField
          id="messaging-verify-token"
          label={t("settings.messaging.created.verifyToken")}
          value={values.verifyToken}
        />
      )}
      <div className="flex justify-end pt-2">
        <Button type="button" onClick={onDone} data-testid="messaging-created-done">
          {t("settings.messaging.created.done")}
        </Button>
      </div>
    </div>
  );
}
