import type { components } from "@/lib/api-types.gen";

/** What a partial export left out (career site spec §5.7, P16). */
export type ExportGap = {
  /** The records counted in `omitted`. Zero when only offers were withheld, which are not counted. */
  records: number;
  offers: boolean;
};

export function exportGap(
  file: Pick<components["schemas"]["CandidateExport"], "status" | "omitted" | "offers_status">,
): ExportGap | null {
  if (file.status !== "partial") return null;
  return {
    records: file.omitted.reduce((total, { count }) => total + count, 0),
    offers: file.offers_status === "partial",
  };
}
