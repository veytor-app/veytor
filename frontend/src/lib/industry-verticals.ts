import type { components } from "./api-types.gen";

type IndustryVertical = components["schemas"]["IndustryVertical"];

/** Every vertical of the API, in the order the pickers list them. */
export const INDUSTRY_VERTICALS = [
  "tech_startup",
  "logistics_supply_chain",
  "healthcare",
  "retail_supermarkets",
  "banking_fintech",
  "hr_consulting",
  "energy_utilities",
  "education",
  "manufacturing_industry",
  "real_estate_construction",
  "hospitality_travel",
  "corporate_services",
  "other",
] as const satisfies IndustryVertical[];
