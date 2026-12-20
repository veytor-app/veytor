import type { ReactNode } from "react";

import { Link } from "@tanstack/react-router";

import { Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";

import { PortalSection } from "./portal-section";

function RightRow({
  testId,
  title,
  description,
  action,
}: {
  testId: string;
  title: string;
  description: string;
  action: ReactNode;
}) {
  return (
    <li data-testid={testId} className="flex flex-col gap-3 border-b p-5 last:border-b-0">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <h3 className="font-display text-base font-semibold tracking-tight">{title}</h3>
          <p className="text-muted-foreground text-sm">{description}</p>
        </div>
        {action}
      </div>
    </li>
  );
}

/**
 * The candidate's rights over their data (spec §7.6, §9 S8). Erasing opens its own page, which
 * explains what it does and asks for confirmation; nothing here acts on the data.
 */
export function PortalRights({ organizationSlug }: { organizationSlug: string }) {
  const { t } = useTranslation();

  return (
    <PortalSection id="privacy-rights" title={t("privacy.rights.title")} description={t("privacy.rights.description")}>
      <ul className="bg-card text-card-foreground flex flex-col rounded-md border">
        <RightRow
          testId="privacy-right-erasure"
          title={t("privacy.rights.erasure.title")}
          description={t("privacy.rights.erasure.description")}
          action={
            <Button variant="outline" asChild>
              <Link
                to="/privacy/$organizationSlug/erase"
                params={{ organizationSlug }}
                data-testid="privacy-erase-open"
              >
                <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("privacy.rights.erasure.action")}
              </Link>
            </Button>
          }
        />
      </ul>
    </PortalSection>
  );
}
