import { useCallback } from "react";

import { useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { endPortalSession } from "@/lib/portal";
import type { PortalSearchNotice } from "@/routes/privacy/$organizationSlug/index";

export function useLeavePortal(organizationSlug: string) {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  return useCallback(
    (notice: PortalSearchNotice) => {
      endPortalSession(queryClient);
      void navigate({
        to: "/privacy/$organizationSlug",
        params: { organizationSlug },
        search: { notice },
        replace: true,
      });
    },
    [queryClient, navigate, organizationSlug],
  );
}
