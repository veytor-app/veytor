import { Link } from "@tanstack/react-router";

import { Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";

import { PortalExport } from "./portal-export";
import { PortalSection } from "./portal-section";
import { RightRow } from "./right-row";

/**
 * The candidate's rights over their data (spec §7.6, §9 S8). Erasing opens its own page, which
 * explains what it does and asks for confirmation; the download stays on this page.
 */
export function PortalRights({
  organizationSlug,
  sessionReference,
}: {
  organizationSlug: string;
  sessionReference: string;
}) {
  const { t } = useTranslation();

  return (
    <PortalSection id="privacy-rights" title={t("privacy.rights.title")} description={t("privacy.rights.description")}>
      <ul className="bg-card text-card-foreground flex flex-col shadow-card rounded-xl border">
        <PortalExport key={sessionReference} organizationSlug={organizationSlug} sessionReference={sessionReference} />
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
