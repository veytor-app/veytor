import { useQueries, useQuery } from "@tanstack/react-query";

import type { CareerBlockType } from "@/lib/career-blocks";
import { careerInspirations, careerRevision } from "@/lib/career-site";
import { unchangedSections } from "@/lib/career-template-texts";
import { INDUSTRY_VERTICALS } from "@/lib/industry-verticals";

type TemplateTextCheck = { status: "checking" | "failed" } | { status: "checked"; sections: CareerBlockType[] };

/**
 * The sections of one revision that still carry catalogue texts. A document does not record its preset,
 * and the gallery offers every vertical, so it is compared with all of them, in the revision's language.
 */
export function useTemplateTexts(unitId: string, revisionId: string | undefined): TemplateTextCheck {
  const revision = useQuery({ ...careerRevision(unitId, revisionId ?? ""), enabled: !!revisionId });
  const language = revision.data?.language;
  const catalogue = useQueries({
    queries: INDUSTRY_VERTICALS.map((vertical) => ({
      ...careerInspirations(vertical, language ?? "en-US"),
      enabled: !!language,
      // The catalogue does not change while the app is open.
      staleTime: Number.POSITIVE_INFINITY,
      gcTime: Number.POSITIVE_INFINITY,
    })),
  });
  const queries = [revision, ...catalogue];
  // A read that waits for the network cannot be made now, which is no reason to hold the publish back.
  if (queries.some((query) => !query.data && (query.isError || query.isPaused))) return { status: "failed" };
  if (!revision.data || catalogue.some((query) => !query.data)) return { status: "checking" };
  const texts = catalogue.flatMap((query) => query.data?.items.flatMap((item) => item.skeleton_blocks) ?? []);
  return { status: "checked", sections: unchangedSections(revision.data.document.blocks, texts) };
}
