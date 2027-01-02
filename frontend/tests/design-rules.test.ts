import { describe, expect, it } from "vitest";

import { listFiles, readSource, SRC_ROOT } from "./source-files";
import { posix } from "node:path";

const COMPONENT_FILES = listFiles(SRC_ROOT).filter((path) => path.endsWith(".tsx"));

const PALETTE =
  "slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose";
const UTILITY =
  "bg|text|border|border-[trblxy]|ring|ring-offset|outline|fill|stroke|from|via|to|divide|shadow|decoration|accent|caret|placeholder";

/** AC-G9: hardcoded colors and raw palette classes in components. */
const HARDCODED_COLOR_PATTERNS: readonly [string, RegExp][] = [
  ["hex color", /#[0-9a-fA-F]{3,8}\b/],
  ["rgb() color", /\brgba?\(/],
  ["hsl() color", /\bhsla?\(/],
  ["oklch() color", /\boklch\(/],
  ["raw palette class", new RegExp(`\\b(?:${UTILITY})-(?:white|black|(?:${PALETTE})-\\d{2,3})\\b`)],
];

/** BRAND_GUIDELINES.md section 6 and theming rule 6. */
const BANNED_STYLE_PATTERNS: readonly [string, RegExp][] = [
  ["glassmorphism", /\bbackdrop-blur/],
  ["heavy shadow", /\bshadow-(?:lg|xl|2xl)\b/],
  ["gradient", /\bbg-(?:linear|radial|conic|gradient)-/],
  ["sparkle icon", /\bSparkles?\b/],
];

/** Strips Tailwind variant prefixes (`hover:`, `data-[state=open]:`, `md:peer-[x]:`) and the `!` modifier. */
function baseUtility(token: string): string {
  return token.replace(/^(?:(?:[^:[\]]|\[[^\]]*\])+:)*/, "").replace(/^!|!$/g, "");
}

/** Every whitespace-separated, class-like token of a source line with its variant prefixes removed. */
function utilities(line: string): string[] {
  return line
    .split(/[\s"'`{}()]+/)
    .filter(Boolean)
    .map(baseUtility);
}

/** `BRAND_GUIDELINES.md` section 5: three shadow tokens, and no other shadow. */
const SHADOW_TOKENS = new Set(["shadow-none", "shadow-control", "shadow-card", "shadow-overlay"]);

function isShadowUtility(utility: string): boolean {
  return /^shadow(?:-|$)/.test(utility) && !SHADOW_TOKENS.has(utility);
}

/** `--accent` is the cobalt tint of a status or a person, so it is off-limits for hover and focus states. */
function isAccentColorUtility(utility: string): boolean {
  return /^(?:bg|text|border|ring|outline|fill|stroke|from|via|to)-accent(?:-foreground)?(?:\/\d+)?$/.test(utility);
}

/** The only files with the cobalt tint: the badge primitive's variant and a person's avatar. */
const ACCENT_ALLOWED_FILES = ["components/ui/badge.tsx", "components/brand/person-avatar.tsx"];

/**
 * Signal Jade utilities allowed in one file only, never a hover or focus state. An active consent
 * is a high-signal state (`BRAND_GUIDELINES.md` §3: "verified consent"; `FRONTEND_GUIDELINES.md`
 * §3.C): its status badge, shared by the privacy portal and the staff candidate pages, and nothing
 * else in that file.
 */
const SIGNAL_ALLOWED_UTILITIES: Record<string, readonly string[]> = {
  "components/privacy/consent-status-badge.tsx": ["bg-signal-subtle", "text-signal-foreground"],
  // A high match score and its micro-bar (`BRAND_GUIDELINES.md` §3, `FRONTEND_GUIDELINES.md` §B).
  "components/matching/fit-badge.tsx": ["bg-signal", "bg-signal-subtle", "text-signal-foreground"],
};

function isSignalUtility(utility: string): boolean {
  return /-signal(?:-|$|\/)/.test(utility);
}

function findUtilityViolations(name: string, test: (utility: string) => boolean, files = COMPONENT_FILES): string[] {
  return files.flatMap((path) =>
    readSource(path)
      .split("\n")
      .flatMap((line, index) => (utilities(line).some(test) ? [`${path}:${index + 1} ${name}`] : [])),
  );
}

/** Spec section 7 rule 6: every rendered `lucide-react` icon is 16 or 18 px with `strokeWidth={1.75}`. */
function findIconViolations(): string[] {
  return COMPONENT_FILES.flatMap((path) => {
    const source = readSource(path);
    const names = [...source.matchAll(/import\s+\{([^}]*)\}\s+from\s+"lucide-react"/g)].flatMap(([, list]) =>
      (list ?? "")
        .split(",")
        .map((name) => name.trim())
        .filter((name) => name && !name.startsWith("type ")),
    );
    if (/import\s+type\s+\{[^}]*\bLucideIcon\b[^}]*\}\s+from\s+"lucide-react"/.test(source)) {
      names.push("Icon");
    }
    return names.flatMap((name) =>
      [...source.matchAll(new RegExp(`<${name}\\b[^>]*?/?>`, "g"))]
        .filter(([tag]) => !/\bsize=\{(?:16|18)\}/.test(tag) || !/\bstrokeWidth=\{1\.75\}/.test(tag))
        .map(([tag]) => `${path} ${tag}`),
    );
  });
}

function findViolations(patterns: readonly [string, RegExp][]): string[] {
  return COMPONENT_FILES.flatMap((path) =>
    readSource(path)
      .split("\n")
      .flatMap((line, index) =>
        patterns.filter(([, pattern]) => pattern.test(line)).map(([name]) => `${path}:${index + 1} ${name}`),
      ),
  );
}

describe("design rules", () => {
  it("scans the component files", () => {
    expect(COMPONENT_FILES.length).toBeGreaterThan(0);
  });

  it("use semantic color tokens only (AC-G9)", () => {
    expect(findViolations(HARDCODED_COLOR_PATTERNS)).toEqual([]);
  });

  it("contain no banned AI-slop styles", () => {
    expect(findViolations(BANNED_STYLE_PATTERNS)).toEqual([]);
  });

  it("detect each kind of hardcoded color", () => {
    const samples = [
      'className="text-white"',
      'className="bg-zinc-900"',
      "color: #14B8A6",
      "rgb(0 0 0)",
      "hsl(0 0% 0%)",
    ];
    for (const sample of samples) {
      expect(HARDCODED_COLOR_PATTERNS.some(([, pattern]) => pattern.test(sample))).toBe(true);
    }
    expect(HARDCODED_COLOR_PATTERNS.some(([, pattern]) => pattern.test('className="bg-signal text-foreground"'))).toBe(
      false,
    );
  });

  it("render every lucide icon at 16 or 18 px with strokeWidth 1.75 (spec section 7 rule 6)", () => {
    expect(findIconViolations()).toEqual([]);
  });

  it("use only the three shadow tokens (BRAND_GUIDELINES.md section 5)", () => {
    expect(findUtilityViolations("shadow", isShadowUtility)).toEqual([]);
  });

  it("keep the accent and Signal Jade off hover and focus states (spec section 7 rule 7)", () => {
    const accentFiles = COMPONENT_FILES.filter(
      (path) => !ACCENT_ALLOWED_FILES.some((allowed) => path.endsWith(allowed)),
    );
    expect(findUtilityViolations("accent color", isAccentColorUtility, accentFiles)).toEqual([]);
    for (const file of ACCENT_ALLOWED_FILES) {
      const source = COMPONENT_FILES.filter((path) => path.endsWith(file))
        .map(readSource)
        .join("\n");
      expect(source).toContain("bg-accent text-accent-foreground");
      expect(source).not.toMatch(/(?:hover|focus|focus-visible|active):[^\s"]*accent/);
    }
    const strictFiles = COMPONENT_FILES.filter(
      (path) => !Object.keys(SIGNAL_ALLOWED_UTILITIES).some((allowed) => path.endsWith(allowed)),
    );
    expect(findUtilityViolations("signal color", isSignalUtility, strictFiles)).toEqual([]);
    for (const [file, allowed] of Object.entries(SIGNAL_ALLOWED_UTILITIES)) {
      const files = COMPONENT_FILES.filter((path) => path.endsWith(file));
      expect(files).toHaveLength(1);
      expect(
        findUtilityViolations(
          "signal color",
          (utility) => isSignalUtility(utility) && !allowed.includes(utility),
          files,
        ),
      ).toEqual([]);
    }
  });

  it("detect shadow, accent, and icon violations", () => {
    for (const sample of [
      "shadow-xs",
      "hover:shadow-[0_0_0_1px_var(--border)]",
      "md:peer-data-[variant=inset]:shadow-sm",
    ]) {
      expect(isShadowUtility(baseUtility(sample)), sample).toBe(true);
    }
    for (const sample of ["shadow-none", "shadow-card", "sm:shadow-overlay"]) {
      expect(isShadowUtility(baseUtility(sample)), sample).toBe(false);
    }
    expect(utilities('"transition-[color,box-shadow]"').some(isShadowUtility)).toBe(false);
    for (const sample of ["hover:text-accent-foreground", "focus:bg-accent", "dark:hover:bg-accent/50"]) {
      expect(isAccentColorUtility(baseUtility(sample)), sample).toBe(true);
    }
    expect(isAccentColorUtility(baseUtility("hover:bg-sidebar-accent"))).toBe(false);
  });
});

/**
 * The E2E string audit skips `[data-user-content]`, text that comes from the user's account. Only
 * the files listed here may mark text that way, so the marker cannot hide untranslated copy. A
 * file uses the marker when it contains the attribute, or imports or re-exports a module that
 * uses it (a shared `USER_CONTENT` constant), so a shared constant cannot carry the marker into a
 * file that is not listed.
 */
const USER_CONTENT_FILES = [
  "src/components/ai-settings/ai-settings-page.tsx",
  "src/components/analytics/analytics-page.tsx",
  "src/components/analytics/drilldown-dialog.tsx",
  "src/components/analytics/filters.tsx",
  "src/components/analytics/widgets.tsx",
  "src/components/api-keys/api-keys-page.tsx",
  "src/components/api-keys/create-api-key-dialog.tsx",
  "src/components/assessments/dialog.tsx",
  "src/components/assessments/staff-assessments.tsx",
  "src/components/auth/accept-invitation-page.tsx",
  "src/components/booking-page/booked-view.tsx",
  "src/components/booking-page/booking-document.tsx",
  "src/components/booking-page/slot-booking.tsx",
  "src/components/business-units/active-unit-card.tsx",
  "src/components/business-units/business-unit-page.tsx",
  "src/components/business-units/business-units-page.tsx",
  "src/components/candidates/candidate-documents.tsx",
  "src/components/candidates/candidate-name.tsx",
  "src/components/candidates/candidate-notice.tsx",
  "src/components/candidates/candidate-page.tsx",
  "src/components/candidates/candidates-page.tsx",
  "src/components/candidates/consent-summary.tsx",
  "src/components/candidates/document-review.tsx",
  "src/components/candidates/privacy-register-page.tsx",
  "src/components/candidates/privacy-request-status.tsx",
  "src/components/candidates/review-resolution-dialog.tsx",
  "src/components/careers/application-parts.tsx",
  "src/components/careers/apply-page.tsx",
  "src/components/careers/apply-receipt.tsx",
  "src/components/careers/confirmation-emails-card.tsx",
  "src/components/careers/talent-pool-form.tsx",
  "src/components/imports/history-page.tsx",
  "src/components/imports/import-page.tsx",
  "src/components/imports/mapping-editor.tsx",
  "src/components/imports/preview-table.tsx",
  "src/components/imports/value-mapping.tsx",
  "src/components/interview-room/attempt.tsx",
  "src/components/jobs/careers-pages.tsx",
  "src/components/jobs/job-architect-panel.tsx",
  "src/components/jobs/job-compliance.tsx",
  "src/components/jobs/job-details.tsx",
  "src/components/jobs/job-editor.tsx",
  "src/components/jobs/job-location.tsx",
  "src/components/jobs/job-page.tsx",
  "src/components/jobs/job-workflow.tsx",
  "src/components/jobs/jobs-page.tsx",
  "src/components/jobs/user-content.ts",
  "src/components/license/license-page.tsx",
  "src/components/matching/fit-breakdown.tsx",
  "src/components/matching/fit-explanation.tsx",
  "src/components/matching/matches-page.tsx",
  "src/components/mcp/connect-panel.tsx",
  "src/components/mcp/create-key-dialog.tsx",
  "src/components/mcp/decisions-section.tsx",
  "src/components/mcp/keys-section.tsx",
  "src/components/mcp/playground.tsx",
  "src/components/mcp/tool-form.tsx",
  "src/components/mcp/user-content.tsx",
  "src/components/mcp/webhook-deliveries.tsx",
  "src/components/mcp/webhook-dialog.tsx",
  "src/components/mcp/webhooks-section.tsx",
  "src/components/offer-page/offer-document.tsx",
  "src/components/offer-page/parts.tsx",
  "src/components/offers/offer-actions.tsx",
  "src/components/offers/offer-display.tsx",
  "src/components/offers/offer-editor.tsx",
  "src/components/offers/offer-section.tsx",
  "src/components/offers/offers-page.tsx",
  "src/components/overview/attention.tsx",
  "src/components/overview/flow-panel.tsx",
  "src/components/overview/open-jobs.tsx",
  "src/components/overview/overview-page.tsx",
  "src/components/pipeline/application-assessments.tsx",
  "src/components/pipeline/application-intake.tsx",
  "src/components/pipeline/application-scorecards.tsx",
  "src/components/pipeline/application-sheet.tsx",
  "src/components/pipeline/assessment-automation.tsx",
  "src/components/pipeline/automation-editor.tsx",
  "src/components/pipeline/automation-runs.tsx",
  "src/components/pipeline/board-column.tsx",
  "src/components/pipeline/board.tsx",
  "src/components/pipeline/intake-drops.tsx",
  "src/components/pipeline/intake.tsx",
  "src/components/pipeline/interviews-list.tsx",
  "src/components/pipeline/pipeline-index.tsx",
  "src/components/pipeline/recorded-interviews.tsx",
  "src/components/pipeline/rediscovery-column.tsx",
  "src/components/pipeline/rediscovery-sheet.tsx",
  "src/components/pipeline/scorecard-sheet.tsx",
  "src/components/pipeline/stage-settings.tsx",
  "src/components/privacy/applications-to-confirm.tsx",
  "src/components/privacy/consent-card.tsx",
  "src/components/privacy/consent-receipt-page.tsx",
  "src/components/privacy/erase-page.tsx",
  "src/components/privacy/erasure-receipt.tsx",
  "src/components/privacy/erasure-states.tsx",
  "src/components/privacy/notice-text.tsx",
  "src/components/privacy/phone-requests.tsx",
  "src/components/privacy/portal-applications.tsx",
  "src/components/privacy/portal-evaluations.tsx",
  "src/components/privacy/portal-format.ts",
  "src/components/privacy/portal-home.tsx",
  "src/components/privacy/portal-request-page.tsx",
  "src/components/privacy/portal-requests.tsx",
  "src/components/privacy/review-request-page.tsx",
  "src/components/referrals/job-referral.tsx",
  "src/components/referrals/referrals-page.tsx",
  "src/components/resumes/resume-choice.tsx",
  "src/components/resumes/resume-section.tsx",
  "src/components/resumes/resume-viewer.tsx",
  "src/components/roles/roles-page.tsx",
  "src/components/scheduling/calendar-page.tsx",
  "src/components/scheduling/interview-details.tsx",
  "src/components/scheduling/interviews-section.tsx",
  "src/components/scheduling/my-interviews.tsx",
  "src/components/scheduling/pool-availability.tsx",
  "src/components/scheduling/pool-dialog.tsx",
  "src/components/scheduling/pools-page.tsx",
  "src/components/scheduling/schedule-dialog.tsx",
  "src/components/screening-page/screening-document.tsx",
  "src/components/shell/business-unit-switcher.tsx",
  "src/components/shell/command-palette.tsx",
  "src/components/shell/user-menu.tsx",
  "src/components/spam/cluster-page.tsx",
  "src/components/spam/clusters-page.tsx",
  "src/components/sso/sso-settings-page.tsx",
  "src/components/talent-pool/contact.tsx",
  "src/components/talent-pool/justification.tsx",
  "src/components/talent-pool/results-table.tsx",
  "src/components/talent-pool/search-chips.tsx",
  "src/components/talent-pool/search-problem.tsx",
  "src/components/team/memberships-editor.tsx",
  "src/components/team/team-page.tsx",
  "src/routes/_app/recorded-interviews/$interviewId.tsx",
];

const IMPORT_PATTERNS = [/\bfrom\s*["']([^"']+)["']/g, /\bimport\s*\(?\s*["']([^"']+)["']/g];
const RE_EXPORT_PATTERN = /^export\b[^;]*?\bfrom\s*["']([^"']+)["']/gm;
/** A module-level value export: `export const`, `let`, `var`, or an `export { ... }` list. */
const VALUE_EXPORT_PATTERN = /^export\s+(?:const|let|var|\{)/m;

/** The source file a module specifier of `importer` names, or `undefined` for a package import. */
function resolveSpecifier(importer: string, specifier: string, files: ReadonlySet<string>): string | undefined {
  let base: string;
  if (specifier.startsWith("@/")) {
    base = posix.join("src", specifier.slice(2));
  } else if (specifier.startsWith(".")) {
    base = posix.join(posix.dirname(importer), specifier);
  } else {
    return undefined;
  }
  const candidates = [base, `${base}.ts`, `${base}.tsx`, `${base}/index.ts`, `${base}/index.tsx`];
  return candidates.find((candidate) => files.has(candidate));
}

function specifiers(source: string, patterns: readonly RegExp[]): string[] {
  return patterns.flatMap((pattern) => [...source.matchAll(pattern)].flatMap((match) => match[1] ?? []));
}

/**
 * Every file that uses the user content marker, sorted. A file uses it when it contains the
 * attribute, or imports a module that provides it. A module provides the marker when it contains
 * the attribute and exports a value (a shared constant such as `USER_CONTENT`), or re-exports
 * from a module that provides it. Importing a component that renders the marker is not a use.
 */
function userContentFiles(sources: ReadonlyMap<string, string>): string[] {
  const files = new Set(sources.keys());
  const marked = [...sources].filter(([, source]) => source.includes("data-user-content"));
  const providers = new Set(marked.filter(([, source]) => VALUE_EXPORT_PATTERN.test(source)).map(([path]) => path));
  const providedBy = (path: string, source: string, patterns: readonly RegExp[]) =>
    specifiers(source, patterns).some((specifier) => providers.has(resolveSpecifier(path, specifier, files) ?? ""));
  let grew = true;
  while (grew) {
    grew = false;
    for (const [path, source] of sources) {
      if (!providers.has(path) && providedBy(path, source, [RE_EXPORT_PATTERN])) {
        providers.add(path);
        grew = true;
      }
    }
  }
  const users = new Set(marked.map(([path]) => path));
  for (const [path, source] of sources) {
    if (providers.has(path) || providedBy(path, source, IMPORT_PATTERNS)) {
      users.add(path);
    }
  }
  return [...users].toSorted();
}

describe("user content marker", () => {
  it("appears only in the files that render account data", () => {
    const sources = new Map(
      listFiles(SRC_ROOT)
        .filter((path) => /\.tsx?$/.test(path))
        .map((path) => [path, readSource(path)] as const),
    );
    expect(userContentFiles(sources)).toEqual(USER_CONTENT_FILES);
  });

  it("counts a file that imports a shared marker without the attribute", () => {
    const marker = 'export const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;';
    const sources = new Map([
      ["src/a/marker.ts", marker],
      ["src/a/relative.tsx", 'import { USER_CONTENT } from "./marker";'],
      ["src/b/alias.tsx", 'import {\n  USER_CONTENT,\n} from "@/a/marker";'],
      ["src/b/barrel.ts", 'export { USER_CONTENT } from "../a/marker";'],
      ["src/c/through-barrel.tsx", "import { USER_CONTENT } from '@/b/barrel';"],
      ["src/c/unrelated.tsx", 'import { cn } from "@/lib/utils";\nimport { useState } from "react";'],
      ["src/lib/utils.ts", "export const cn = () => '';"],
      ["src/d/name.tsx", 'export function Name() {\n  return <span data-user-content="" />;\n}'],
      ["src/d/page.tsx", 'import { Name } from "./name";'],
    ]);
    expect(userContentFiles(sources)).toEqual([
      "src/a/marker.ts",
      "src/a/relative.tsx",
      "src/b/alias.tsx",
      "src/b/barrel.ts",
      "src/c/through-barrel.tsx",
      "src/d/name.tsx",
    ]);
  });
});
