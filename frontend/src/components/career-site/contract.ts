// Temporary: the names of career builder v2, spec section 3. The generated types replace this file.
import type { components } from "@/lib/api-types.gen";
import type { CareerBlock, CareerTheme } from "@/lib/career-site";

type Schema = components["schemas"];

export type CareerArchetype =
  | "editorial_minimal"
  | "ai_native"
  | "consumer_immersive"
  | "b2b_transparent"
  | "fintech_modern"
  | "lifestyle_retail"
  | "creative_studio"
  | "mobility_frontline"
  | "marketplace_scale"
  | "modern_enterprise";
export type SurfaceStyle = "flat" | "elevated" | "glass" | "bordered";
export type CornerRadius = "sharp" | "medium" | "rounded" | "pill";
export type Density = "airy" | "balanced" | "compact";
export type HeroVariant = "editorial_centered" | "split_asymmetric" | "bold_banner" | "manifesto";

export type SiteTheme = CareerTheme & {
  archetype?: CareerArchetype;
  surface_style?: SurfaceStyle;
  corner_radius?: CornerRadius;
  density?: Density;
  hero_variant?: HeroVariant;
};

export type HiringStep = { step_number: number; title: string; description: string; duration_hint: string };

export type SiteBlock =
  | CareerBlock
  | { id?: string; type: "hiring_process"; title: string; subtitle: string; steps: HiringStep[] }
  | { id?: string; type: "problem_spaces"; title: string; items: Schema["CareerSiteFeature"][] }
  | { id?: string; type: "talent_pool_cta"; headline: string; description: string; button_label: string }
  | {
      id?: string;
      type: "work_model_highlight";
      title: string;
      model_summary: string;
      highlights: Schema["CareerSiteFeature"][];
    };
