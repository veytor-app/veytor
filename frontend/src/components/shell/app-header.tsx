import { useTranslation } from "react-i18next";

import { ThemeToggle } from "@/components/theme/theme-toggle";
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from "@/components/ui/breadcrumb";
import { Separator } from "@/components/ui/separator";
import { SidebarTrigger } from "@/components/ui/sidebar";

import { CommandPalette } from "./command-palette";
import { LocaleSwitcher } from "./locale-switcher";
import type { PageMeta } from "./page-meta";
import { UserMenu } from "./user-menu";

export function AppHeader({ page }: { page: PageMeta }) {
  const { t } = useTranslation();

  return (
    <header
      data-testid="app-header"
      className="bg-background sticky top-0 z-20 flex h-20 shrink-0 items-center gap-3 px-2 sm:px-4 lg:px-6 2xl:px-10"
    >
      <div className="flex max-w-full min-w-0 items-center gap-3 flex-1">
        <SidebarTrigger data-testid="sidebar-toggle" aria-label={t("shell.toggleSidebar")} />
        <Separator orientation="vertical" className="h-6!" />
        <Breadcrumb data-testid="breadcrumb" aria-label={t("shell.breadcrumbLabel")} className="min-w-0">
          <BreadcrumbList className="flex-nowrap">
            {page.groupKey ? (
              <>
                <BreadcrumbItem className="text-muted-foreground whitespace-nowrap max-xl:hidden">
                  {t(page.groupKey)}
                </BreadcrumbItem>
                <BreadcrumbSeparator className="max-xl:hidden" />
              </>
            ) : null}
            <BreadcrumbItem className="min-w-0">
              <BreadcrumbPage className="truncate font-semibold">{t(page.titleKey)}</BreadcrumbPage>
            </BreadcrumbItem>
          </BreadcrumbList>
        </Breadcrumb>
      </div>
      <div className="ml-auto flex shrink-0 items-center gap-1.5">
        <CommandPalette />
        <LocaleSwitcher />
        <ThemeToggle />
        <UserMenu />
      </div>
    </header>
  );
}
