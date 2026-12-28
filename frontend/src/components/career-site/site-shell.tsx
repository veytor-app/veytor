import type { CSSProperties, ReactNode } from "react";

import { useTranslation } from "react-i18next";

import type { SiteTheme } from "@/components/career-site/contract";
import { RADII, SURFACES } from "@/components/career-site/site-style";
import type { CareerLanguage } from "@/lib/career-site";

export const SITE_HEADING = "font-[family-name:var(--career-heading)] font-semibold tracking-tight";

/** A published site's theme and header. The app's tokens are remapped, so app components take the site's colors. */
export function SiteShell({
  theme,
  name,
  language,
  standalone,
  headerEnd,
  lang,
  children,
}: {
  theme: SiteTheme;
  name: ReactNode;
  language: CareerLanguage;
  standalone: boolean;
  headerEnd?: ReactNode;
  lang?: string;
  children: ReactNode;
}) {
  const { t } = useTranslation(undefined, { lng: language });
  const surface = theme.surfaces[theme.theme_mode];
  const radius = RADII[theme.corner_radius ?? "medium"];
  const card = SURFACES[theme.surface_style ?? "flat"];
  const style = {
    "--career-radius": radius.card,
    "--career-control-radius": radius.control,
    "--career-card-border-width": card.width,
    "--career-card-border": card.border,
    "--career-card-fill": card.fill,
    "--career-card-shadow": card.shadow,
    "--career-card-blur": card.blur,
    "--career-surface": surface.surface,
    "--career-ink": surface.body_text,
    "--career-primary": theme.palette.primary,
    "--career-control-border": "color-mix(in srgb, var(--career-ink) 55%, var(--career-surface))",
    "--career-on-primary": theme.palette.on_primary,
    colorScheme: theme.theme_mode,
    fontFamily: theme.font_pair === "veytor" ? "var(--font-sans)" : "system-ui, sans-serif",
    "--career-heading":
      theme.font_pair === "system_serif"
        ? "Georgia, serif"
        : theme.font_pair === "system_sans"
          ? "system-ui, sans-serif"
          : "var(--font-display)",
  } as CSSProperties;
  return (
    <article
      lang={lang}
      style={style}
      className="bg-[var(--career-surface)] break-words text-[var(--career-ink)] [--border:color-mix(in_srgb,var(--career-ink)_25%,var(--career-surface))] [--muted-foreground:var(--career-ink)] [--background:var(--career-surface)] [--foreground:var(--career-ink)] [--card:var(--career-surface)] [--card-foreground:var(--career-ink)] [--secondary:var(--career-surface)] [--secondary-foreground:var(--career-ink)] [--input:var(--career-control-border)] [--ring:var(--career-primary)] [--primary:var(--career-primary)] [--primary-foreground:var(--career-on-primary)] [--accent:color-mix(in_srgb,var(--career-ink)_8%,var(--career-surface))] [--accent-foreground:var(--career-ink)] [&_h3]:font-[family-name:var(--career-heading)]"
      data-testid="career-site-renderer"
      data-archetype={theme.archetype ?? "editorial_minimal"}
    >
      <div className={standalone ? "@container mx-auto min-h-dvh max-w-4xl" : "@container"}>
        <header className="flex items-center gap-3 border-b px-5 py-4 @lg:px-10">
          {theme.logo_url && standalone && (
            <img
              src={theme.logo_url}
              alt=""
              referrerPolicy="no-referrer"
              className="max-h-10 max-w-32 object-contain"
            />
          )}
          <span className={`${SITE_HEADING} text-lg`}>{name}</span>
          {theme.logo_url && !standalone && <span className="text-xs">{t("jobs.careerSite.logoPublicOnly")}</span>}
          {headerEnd && <div className="ms-auto">{headerEnd}</div>}
        </header>
        {children}
      </div>
    </article>
  );
}
