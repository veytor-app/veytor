import type { ReactNode } from "react";

import { Link } from "@tanstack/react-router";

import { ArrowLeft, ShieldAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import type { PageAccess } from "@/lib/access";

import { PageHeader } from "./page-header";
import { useCanAccess } from "./use-nav-access";

/**
 * The `403` page (spec §11 S5 AC 5): shown in place of a page the signed-in user's permissions do
 * not allow, when they open it directly. It never says which permission is missing.
 */
export function ForbiddenContent() {
  const { t } = useTranslation();

  return (
    <div data-testid="forbidden-page" className="flex flex-col gap-4">
      <PageHeader title={t("errors.forbidden.title")} />
      <div className="bg-card flex items-start gap-3 shadow-card rounded-xl border p-5">
        <ShieldAlert
          size={18}
          strokeWidth={1.75}
          aria-hidden="true"
          className="text-muted-foreground mt-0.5 shrink-0"
        />
        <div className="flex flex-col gap-1">
          <p data-testid="forbidden-status" className="text-muted-foreground text-xs tabular-nums">
            {t("errors.forbidden.status")}
          </p>
          <p className="text-card-foreground text-sm">{t("errors.forbidden.description")}</p>
        </div>
      </div>
      <div>
        <Button asChild variant="outline" size="sm">
          <Link to="/" data-testid="forbidden-home-link">
            <ArrowLeft size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("errors.forbidden.backHome")}
          </Link>
        </Button>
      </div>
    </div>
  );
}

/**
 * Renders `children` only when the user may open a page that needs `access`, else the `403` page.
 * Children mount only when allowed, so a forbidden page never asks the API for its data.
 */
export function RequireAccess({ access, children }: { access: PageAccess | undefined; children: ReactNode }) {
  const canAccess = useCanAccess();
  return canAccess(access) ? children : <ForbiddenContent />;
}
