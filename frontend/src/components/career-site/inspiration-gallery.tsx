import { useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import {
  type CareerDocument,
  type CareerInspiration,
  type CareerLanguage,
  type CareerSettings,
  type CareerVertical,
  careerInspirations,
} from "@/lib/career-site";
import { INDUSTRY_VERTICALS } from "@/lib/industry-verticals";

import { SiteRenderer } from "./site-renderer";

type GalleryProps = {
  /** The vertical of the unit, shown first. */
  unitVertical: CareerVertical | null;
  language: CareerLanguage;
  surfaces: CareerSettings["surfaces"];
  name: string;
  /** The logo of the current site, which a new base keeps. */
  logoUrl: string | null;
  busy: boolean;
  /** Unsaved edits would be lost under a new base. */
  unsaved: boolean;
  onUse: (document: CareerDocument) => void;
};

export function InspirationGallery({ unitVertical, onUse, ...card }: GalleryProps) {
  const { t } = useTranslation();
  const [vertical, setVertical] = useState<CareerVertical>(unitVertical ?? "other");
  const query = useQuery(careerInspirations(vertical, card.language));
  return (
    <div className="grid min-w-0 gap-3" data-testid="career-inspirations">
      <label className="grid max-w-xs gap-1 text-sm">
        {t("jobs.careerSite.gallery.vertical")}
        <select
          value={vertical}
          onChange={(event) => {
            const chosen = INDUSTRY_VERTICALS.find((item) => item === event.target.value);
            if (chosen) setVertical(chosen);
          }}
          className="bg-background rounded-md border p-2"
          data-testid="career-inspiration-vertical"
        >
          {INDUSTRY_VERTICALS.map((item) => (
            <option key={item} value={item}>
              {t(`settings.businessUnits.verticals.${item}`)}
            </option>
          ))}
        </select>
      </label>
      {card.unsaved && (
        <p role="status" className="bg-warning-subtle rounded-md border p-3 text-sm">
          {t("jobs.careerSite.gallery.unsaved")}
        </p>
      )}
      {query.isError ? (
        <QueryError
          error={query.error}
          message={t("jobs.careerSite.gallery.failed")}
          retryLabel={t("jobs.retry")}
          onRetry={() => void query.refetch()}
          testId="career-inspirations-error"
        />
      ) : query.isPending ? (
        <QueryLoading testId="career-inspirations-loading" label={t("jobs.careerSite.loading")} />
      ) : (
        <ul className="grid gap-4 md:grid-cols-3">
          {query.data.items.map((item) => (
            <InspirationCard key={item.id} item={item} onUse={onUse} {...card} />
          ))}
        </ul>
      )}
    </div>
  );
}

function InspirationCard({
  item,
  language,
  surfaces,
  name,
  logoUrl,
  busy,
  unsaved,
  onUse,
}: Omit<GalleryProps, "unitVertical"> & { item: CareerInspiration }) {
  const { t } = useTranslation();
  const theme = item.default_theme;
  return (
    <li
      className="bg-card shadow-card grid grid-rows-[auto_1fr_auto] gap-3 rounded-xl border p-3"
      data-testid={`career-inspiration-${item.id}`}
    >
      {/* A picture of the preset: nothing in it can be read out, focused or clicked. */}
      <div className="h-36 overflow-hidden rounded-md border" aria-hidden="true" inert>
        <div className="[zoom:0.3]">
          <SiteRenderer
            blocks={item.skeleton_blocks}
            theme={{ ...theme, logo_url: null, palette: item.palette, surfaces }}
            language={language}
            name={name}
            roles={() => null}
          />
        </div>
      </div>
      <div className="grid content-start gap-1 text-sm">
        <h3 className="font-display text-base font-semibold">{item.name}</h3>
        <p className="text-muted-foreground">
          {t("jobs.careerSite.gallery.inspiredBy", { brands: item.reference_brands.join(", ") })}
        </p>
        <p>{item.why_it_converts}</p>
      </div>
      <Button
        variant="outline"
        size="sm"
        disabled={busy || unsaved}
        onClick={() => onUse({ version: 2, theme: { ...theme, logo_url: logoUrl }, blocks: item.skeleton_blocks })}
        data-testid={`career-use-${item.id}`}
      >
        {t("jobs.careerSite.gallery.use")}
      </Button>
    </li>
  );
}
