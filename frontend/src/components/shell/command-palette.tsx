import { useCallback, useEffect, useRef, useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { Briefcase, Search } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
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
import { hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { jobsQueryOptions } from "@/lib/jobs/api";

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
      <Icon size={18} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground" />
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
  const me = useMe();
  const { unit } = useActiveBusinessUnit();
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

  // The open jobs of the active unit are read only when the palette is open.
  const openJobs = useQuery({
    ...jobsQueryOptions(unit?.id ?? "", "open"),
    enabled: open && hasUnitPermission(me, unit?.id, "jobs.read"),
  });
  const jobs = openJobs.data?.items ?? [];
  const goToJob = (jobId: string) => {
    setOpen(false);
    void navigate({ to: "/jobs/$jobId", params: { jobId } });
  };

  const go = (item: NavItem) => {
    setOpen(false);
    void navigate({ to: item.to });
  };

  return (
    <>
      <Button
        variant="outline"
        className="text-muted-foreground w-11 justify-start gap-3 font-medium max-lg:justify-center max-lg:px-0! lg:w-64 2xl:w-80"
        onClick={openPalette}
        aria-keyshortcuts="Meta+K Control+K"
        data-testid="command-palette-trigger"
      >
        <Search size={18} strokeWidth={1.75} aria-hidden="true" />
        <span className="hidden lg:inline">{t("shell.commandPalette.trigger")}</span>
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent
          className="top-[12%] overflow-hidden p-0 sm:max-w-2xl"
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
              <CommandEmpty data-testid="command-palette-empty">
                {t(
                  openJobs.isLoading
                    ? "shell.commandPalette.loading"
                    : openJobs.isError
                      ? "shell.commandPalette.failed"
                      : "shell.commandPalette.empty",
                )}
              </CommandEmpty>
              <CommandGroup heading={workspaceGroup}>
                {WORKSPACE_NAV.filter(canOpen).map((item) => (
                  <PaletteItem key={item.testId} item={item} group={workspaceGroup} onSelect={go} />
                ))}
              </CommandGroup>
              {jobs.length > 0 ? (
                <>
                  <CommandSeparator />
                  <CommandGroup heading={t("shell.commandPalette.openJobs")}>
                    {jobs.map((job) => (
                      <CommandItem
                        key={job.id}
                        value={`${job.title} ${job.id}`}
                        onSelect={() => goToJob(job.id)}
                        data-testid={`command-job-${job.id}`}
                      >
                        <Briefcase size={18} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground" />
                        <span className="truncate" {...USER_CONTENT}>
                          {job.title}
                        </span>
                      </CommandItem>
                    ))}
                  </CommandGroup>
                </>
              ) : null}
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
