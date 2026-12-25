import { type RefObject, useRef, useState } from "react";

import { Check, Copy } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";

import { ReplacedNotice } from "./offer-display";

/** The one time a shared offer link is shown: closing the dialog drops it (spec §7.16). */
export function ShareLinkDialog({
  link,
  replaced,
  close,
  returnFocus,
}: {
  link: string | undefined;
  replaced: boolean;
  close: () => void;
  returnFocus: RefObject<HTMLButtonElement | null>;
}) {
  return (
    <Dialog open={link !== undefined} onOpenChange={(open) => (open ? undefined : close())}>
      {link === undefined ? null : (
        <ShareLink link={link} replaced={replaced} close={close} returnFocus={returnFocus} />
      )}
    </Dialog>
  );
}

function ShareLink({
  link,
  replaced,
  close,
  returnFocus,
}: {
  link: string;
  replaced: boolean;
  close: () => void;
  returnFocus: RefObject<HTMLButtonElement | null>;
}) {
  const { t } = useTranslation();
  const [copy, setCopy] = useState<"idle" | "copied" | "failed">("idle");
  const input = useRef<HTMLInputElement>(null);
  async function copyLink() {
    try {
      // `navigator.clipboard` does not exist on a plain HTTP origin.
      await navigator.clipboard.writeText(link);
      setCopy("copied");
    } catch {
      setCopy("failed");
      input.current?.focus();
      input.current?.select();
    }
  }
  return (
    // A click outside would lose a link that cannot be read again.
    <DialogContent
      data-testid="offer-share-dialog"
      className="gap-3 p-4"
      onInteractOutside={(event) => event.preventDefault()}
      // The dialog opens from a mutation, not from a trigger, so it has to say where focus goes back.
      onCloseAutoFocus={(event) => {
        event.preventDefault();
        returnFocus.current?.focus();
      }}
    >
      <DialogTitle>{t("offers.share.title")}</DialogTitle>
      <DialogDescription>{t("offers.share.description")}</DialogDescription>
      <Input
        ref={input}
        readOnly
        value={link}
        aria-label={t("offers.share.link")}
        data-testid="offer-share-url"
        className="font-mono text-xs"
        onFocus={(event) => event.target.select()}
      />
      {replaced ? <ReplacedNotice /> : null}
      <div className="flex flex-wrap items-center justify-end gap-2">
        <span role="status" className="text-muted-foreground mr-auto text-xs" data-testid="offer-share-copy-status">
          {copy === "idle" ? "" : t(`offers.share.${copy}`)}
        </span>
        <Button data-testid="offer-share-copy" disabled={replaced} onClick={() => void copyLink()}>
          {copy === "copied" ? (
            <Check size={16} strokeWidth={1.75} aria-hidden="true" />
          ) : (
            <Copy size={16} strokeWidth={1.75} aria-hidden="true" />
          )}
          {t("offers.share.copy")}
        </Button>
        <Button variant="outline" data-testid="offer-share-close" onClick={close}>
          {t("offers.share.close")}
        </Button>
      </div>
    </DialogContent>
  );
}
