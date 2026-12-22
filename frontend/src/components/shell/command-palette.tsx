import { useCallback, useEffect, useRef, useState } from "react";

import { useNavigate } from "@tanstack/react-router";

import { Search } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
} from "@/components/ui/command";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";

import { type NavItem, SETTINGS_SUB_NAV, WORKSPACE_NAV } from "./nav-items";
import { useCanOpen } from "./use-nav-access";

/** `Cmd+K` on macOS, `Ctrl+K` elsewhere; either modifier opens the palette on every platform. */
export function isPaletteShortcut(event: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey">): boolean {
  return event.key.toLowerCase() === "k" && (event.metaKey || event.ctrlKey) && !event.altKey;
}

type PaletteItemProps = {
  item: NavItem;
  /** The translated group name, so "Settings" also finds its sub-pages. */
  group: string;
  onSelect: (item: NavItem) => void;
};

function PaletteItem({ item, group, onSelect }: PaletteItemProps) {
  const { t } = useTranslation();
  const label = t(item.labelKey);
  const Icon = item.icon;

  return (
    // The value is the translated label, so the list filters in the active locale (AC-S4).
    <CommandItem
      value={label}
      keywords={[group]}
      onSelect={() => onSelect(item)}
      data-testid={`command-item-${item.testId}`}
    >
      <Icon size={16} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground" />
      <span>{label}</span>
    </CommandItem>
  );
}

/**
 * The `Cmd+K` / `Ctrl+K` navigation command palette (spec section 2 item 6, AC-S4). Like the
 * sidebar, it offers only the pages the user's permissions allow (multi-tenant spec §11 S5 AC 5).
 */
export function CommandPalette() {
  const { t } = useTranslation();
  const canOpen = useCanOpen();
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  // Radix returns focus to a Dialog trigger only; this palette opens from anywhere, so it keeps
  // the element that had focus and restores it on close (AC-S4).
  const returnFocusTo = useRef<HTMLElement | null>(null);
  const workspaceGroup = t("nav.groups.workspace");
  const settingsGroup = t("nav.settings");

  const openPalette = useCallback(() => {
    returnFocusTo.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setOpen(true);
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!isPaletteShortcut(event)) {
        return;
      }
      event.preventDefault();
      if (open) {
        setOpen(false);
      } else {
        openPalette();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, openPalette]);

  const go = (item: NavItem) => {
    setOpen(false);
    void navigate({ to: item.to });
  };

  return (
    <>
      <Button
        variant="outline"
        size="sm"
        className="text-muted-foreground h-8 gap-2 px-2 font-normal"
        onClick={openPalette}
        aria-keyshortcuts="Meta+K Control+K"
        data-testid="command-palette-trigger"
      >
        <Search size={16} strokeWidth={1.75} aria-hidden="true" />
        <span className="hidden sm:inline">{t("shell.commandPalette.trigger")}</span>
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent
          className="overflow-hidden p-0"
          data-testid="command-palette"
          onCloseAutoFocus={(event) => {
            const target = returnFocusTo.current;
            returnFocusTo.current = null;
            if (target?.isConnected) {
              event.preventDefault();
              target.focus();
            }
          }}
        >
          <DialogTitle className="sr-only">{t("shell.commandPalette.title")}</DialogTitle>
          <DialogDescription className="sr-only">{t("shell.commandPalette.description")}</DialogDescription>
          {/* cmdk names the input through `aria-labelledby` from this label, not from the placeholder. */}
          <Command loop label={t("shell.commandPalette.title")}>
            <CommandInput placeholder={t("shell.commandPalette.placeholder")} data-testid="command-palette-input" />
            <CommandList label={t("shell.commandPalette.resultsLabel")}>
              <CommandEmpty data-testid="command-palette-empty">{t("shell.commandPalette.empty")}</CommandEmpty>
              <CommandGroup heading={workspaceGroup}>
                {WORKSPACE_NAV.filter(canOpen).map((item) => (
                  <PaletteItem key={item.testId} item={item} group={workspaceGroup} onSelect={go} />
                ))}
              </CommandGroup>
              <CommandSeparator />
              <CommandGroup heading={settingsGroup}>
                {SETTINGS_SUB_NAV.filter(canOpen).map((item) => (
                  <PaletteItem key={item.testId} item={item} group={settingsGroup} onSelect={go} />
                ))}
              </CommandGroup>
            </CommandList>
          </Command>
        </DialogContent>
      </Dialog>
    </>
  );
}
