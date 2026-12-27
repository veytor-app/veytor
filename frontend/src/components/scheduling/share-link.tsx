import { type RefObject, useRef, useState } from "react";

import { Check, Copy } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";

/** The one time a booking link is shown: closing the dialog drops it (spec §7.4). */
export function ShareLinkDialog({
  url,
  close,
  returnFocus,
}: {
  url: string | undefined;
  close: () => void;
  returnFocus: RefObject<HTMLElement | null>;
}) {
  return (
    <Dialog open={url !== undefined} onOpenChange={(open) => (open ? undefined : close())}>
      {url === undefined ? null : <SharedUrl url={url} close={close} returnFocus={returnFocus} />}
    </Dialog>
  );
}

function SharedUrl({
  url,
  close,
  returnFocus,
}: {
  url: string;
  close: () => void;
  returnFocus: RefObject<HTMLElement | null>;
}) {
  const { t } = useTranslation();
  const [copy, setCopy] = useState<"idle" | "copied" | "failed">("idle");
  const input = useRef<HTMLInputElement>(null);
  async function copyUrl() {
    try {
      // `navigator.clipboard` does not exist on a plain HTTP origin.
      await navigator.clipboard.writeText(url);
      setCopy("copied");
    } catch {
      setCopy("failed");
      input.current?.focus();
      input.current?.select();
    }
  }
  const Icon = copy === "copied" ? Check : Copy;
  return (
    // A click outside would lose a link that cannot be read again.
    <DialogContent
      data-testid="scheduling-share-dialog"
      className="gap-3 p-4"
      onInteractOutside={(event) => event.preventDefault()}
      // The dialog opens from a request, not from a trigger, so it has to say where focus goes back.
      onCloseAutoFocus={(event) => {
        event.preventDefault();
        returnFocus.current?.focus();
      }}
    >
      <DialogTitle>{t("interviews.scheduling.share.title")}</DialogTitle>
      <DialogDescription>{t("interviews.scheduling.share.once")}</DialogDescription>
      <Input
        ref={input}
        readOnly
        value={url}
        aria-label={t("interviews.scheduling.share.link")}
        data-testid="scheduling-share-url"
        className="font-mono text-xs"
        onFocus={(event) => event.target.select()}
      />
      <div className="flex flex-wrap items-center justify-end gap-2">
        <span
          role="status"
          className="text-muted-foreground mr-auto text-xs"
          data-testid="scheduling-share-copy-status"
        >
          {copy === "idle" ? "" : t(`interviews.scheduling.share.${copy}`)}
        </span>
        <Button data-testid="scheduling-share-copy" onClick={() => void copyUrl()}>
          <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("interviews.scheduling.share.copy")}
        </Button>
        <Button variant="outline" data-testid="scheduling-share-close" onClick={close}>
          {t("interviews.scheduling.share.close")}
        </Button>
      </div>
    </DialogContent>
  );
}
