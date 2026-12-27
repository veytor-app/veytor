import { type ReactNode, useCallback, useState } from "react";

import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { readPreference, STORAGE_KEYS, writePreference } from "@/lib/preferences";
import { useReadiness } from "@/lib/readiness";

import { AppHeader } from "./app-header";
import { AppSidebar } from "./app-sidebar";
import type { PageMeta } from "./page-meta";
import { useDocumentTitle } from "./use-document-title";

function readSidebarOpen(): boolean {
  return readPreference(STORAGE_KEYS.sidebar) !== "collapsed";
}

export function AppShell({ page, children }: { page: PageMeta; children: ReactNode }) {
  const [open, setOpenState] = useState(readSidebarOpen);
  useDocumentTitle(page);
  // Non-visual: the shell's one API call, `GET /readyz` through the generated client (spec section 5.8).
  useReadiness();

  const setOpen = useCallback((next: boolean) => {
    writePreference(STORAGE_KEYS.sidebar, next ? "expanded" : "collapsed");
    setOpenState(next);
  }, []);

  return (
    <SidebarProvider open={open} onOpenChange={setOpen}>
      <AppSidebar />
      {/* A sheet of paper on the frame: `clip`, not `hidden`, so the header still sticks to the window. */}
      <SidebarInset className="min-w-0 md:my-3 md:mr-3 md:min-h-[calc(100svh-1.5rem)] md:overflow-clip md:rounded-[2rem]">
        <AppHeader page={page} />
        <main className="mx-auto w-full max-w-[1440px] flex-1 p-4 pb-12 sm:p-6 lg:px-8 lg:pt-6 lg:pb-20 2xl:px-12">
          {children}
        </main>
      </SidebarInset>
    </SidebarProvider>
  );
}
