import type { components } from "@/lib/api-types.gen";
export const endpoint = "/v1/business-units/{business_unit_id}/assessment-templates";
export const kinds = ["questionnaire", "technical", "disc"] as const;
export type Template = components["schemas"]["AssessmentTemplateBody"];
