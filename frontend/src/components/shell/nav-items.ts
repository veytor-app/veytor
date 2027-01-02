import type { LucideIcon } from "lucide-react";
import {
  BadgeCheck,
  Briefcase,
  Building2,
  CalendarClock,
  CalendarDays,
  ChartColumn,
  Cpu,
  FileSignature,
  KanbanSquare,
  KeyRound,
  LayoutGrid,
  LockKeyhole,
  LogIn,
  MessagesSquare,
  PanelsTopLeft,
  ScanSearch,
  Settings,
  Share2,
  ShieldCheck,
  UserRoundCheck,
  Users,
  UsersRound,
  Webhook,
} from "lucide-react";

import type { PageAccess } from "@/lib/access";
import type { EnterpriseModule } from "@/lib/license";
import { OFFERS_PAGE_ACCESS } from "@/lib/offers/api";

type NavLabelKey = `nav.${
  | "overview"
  | "jobs"
  | "candidates"
  | "talentPool"
  | "pipeline"
  | "interviews"
  | "offers"
  | "analytics"
  | "referrals"
  | "settings"
  | "settingsTeam"
  | "settingsBusinessUnits"
  | "settingsRoles"
  | "settingsApiKeys"
  | "settingsCareerSite"
  | "settingsCalendar"
  | "settingsInterviewerPools"
  | "settingsAssessments"
  | "settingsMcp"
  | "settingsMessaging"
  | "settingsAi"
  | "settingsSso"
  | "settingsPrivacy"
  | "settingsLicense"}`;

export type NavItem = {
  /** Translation key of the label and of the page heading (spec section 4). */
  labelKey: NavLabelKey;
  to: string;
  testId: string;
  icon: LucideIcon;
  /**
   * The permission the page needs (spec §6.2): navigation hides the item without it, and a direct
   * visit shows the `403` page. A unit permission is checked in the active business unit. No
   * `access` means every signed-in user may open the page.
   */
  access?: PageAccess;
  /** The license module the page needs: navigation hides the item without it. */
  module?: EnterpriseModule;
};

/** The dashboards: `analytics.read` in any unit, or `privacy.read` for the privacy dashboard (spec §7.1). */
export const ANALYTICS_ACCESS: PageAccess = { anyUnit: "analytics.read", orOrg: "privacy.read" };

/** Workspace routes (spec section 4), in the order of the command palette. The Overview needs no permission. */
export const WORKSPACE_NAV: readonly NavItem[] = [
  { labelKey: "nav.overview", to: "/", testId: "nav-overview", icon: LayoutGrid },
  { labelKey: "nav.jobs", to: "/jobs", testId: "nav-jobs", icon: Briefcase, access: { unit: "jobs.read" } },
  {
    labelKey: "nav.candidates",
    to: "/candidates",
    testId: "nav-candidates",
    icon: Users,
    access: { unit: "candidates.read" },
  },
  {
    labelKey: "nav.talentPool",
    to: "/talent-pool",
    testId: "nav-talent-pool",
    icon: ScanSearch,
    access: { unit: "candidates.pii.read" },
  },
  {
    labelKey: "nav.pipeline",
    to: "/pipeline",
    testId: "nav-pipeline",
    icon: KanbanSquare,
    access: { unit: "applications.read" },
  },
  {
    labelKey: "nav.interviews",
    to: "/interviews",
    testId: "nav-interviews",
    icon: CalendarClock,
    access: { unit: "interviews.feedback.write" },
  },
  { labelKey: "nav.offers", to: "/offers", testId: "nav-offers", icon: FileSignature, access: OFFERS_PAGE_ACCESS },
  { labelKey: "nav.analytics", to: "/analytics", testId: "nav-analytics", icon: ChartColumn, access: ANALYTICS_ACCESS },
  {
    labelKey: "nav.referrals",
    to: "/referrals",
    testId: "nav-referrals",
    icon: Share2,
    access: { unit: "referrals.create" },
  },
];

/**
 * The menu's sections: the whole picture first, then the work on a job, then the people. A page of
 * `WORKSPACE_NAV` belongs to exactly one section.
 */
export const NAV_SECTIONS = [
  { id: "summary", labelKey: null, testIds: ["nav-overview", "nav-analytics"] },
  {
    id: "hiring",
    labelKey: "nav.groups.hiring",
    testIds: ["nav-jobs", "nav-pipeline", "nav-interviews", "nav-offers"],
  },
  {
    id: "people",
    labelKey: "nav.groups.people",
    testIds: ["nav-candidates", "nav-talent-pool", "nav-referrals"],
  },
] as const;

/**
 * The sidebar Settings link; `/settings` redirects to the first sub-page the user may open (AC-R3).
 * It is shown when the user may open at least one sub-page.
 */
export const SETTINGS_NAV: NavItem = {
  labelKey: "nav.settings",
  to: "/settings",
  testId: "nav-settings",
  icon: Settings,
};

/** Settings sub-pages, in sub-nav order (spec section 4), with the permission each needs (spec §6.2). */
export const SETTINGS_SUB_NAV: readonly NavItem[] = [
  {
    labelKey: "nav.settingsTeam",
    to: "/settings/team",
    testId: "nav-settings-team",
    icon: UsersRound,
    access: { org: "users.read" },
  },
  {
    labelKey: "nav.settingsBusinessUnits",
    to: "/settings/business-units",
    testId: "nav-settings-business-units",
    icon: Building2,
    access: { org: "business_units.manage" },
  },
  {
    labelKey: "nav.settingsRoles",
    to: "/settings/roles",
    testId: "nav-settings-roles",
    icon: ShieldCheck,
    access: { org: "roles.read" },
  },
  {
    labelKey: "nav.settingsApiKeys",
    to: "/settings/api-keys",
    testId: "nav-settings-api-keys",
    icon: KeyRound,
    access: { org: "api_keys.manage" },
  },
  {
    labelKey: "nav.settingsMcp",
    to: "/settings/mcp-and-webhooks",
    testId: "nav-settings-mcp",
    icon: Webhook,
    access: { anyOrg: ["mcp_keys.manage_own", "webhooks.manage"] },
  },
  {
    labelKey: "nav.settingsMessaging",
    to: "/settings/messaging",
    testId: "nav-settings-messaging",
    icon: MessagesSquare,
    access: { org: "messaging.manage" },
  },
  {
    labelKey: "nav.settingsAi",
    to: "/settings/ai",
    testId: "nav-settings-ai",
    icon: Cpu,
    access: { org: "llm_credentials.manage" },
  },
  {
    labelKey: "nav.settingsSso",
    to: "/settings/sso",
    testId: "nav-settings-sso",
    icon: LogIn,
    access: { org: "sso.manage" },
    module: "sso_saml",
  },
  {
    labelKey: "nav.settingsPrivacy",
    to: "/settings/privacy",
    testId: "nav-settings-privacy",
    icon: LockKeyhole,
    access: { org: "privacy.read" },
  },
  {
    labelKey: "nav.settingsCareerSite",
    to: "/settings/career-site",
    testId: "nav-settings-career-site",
    icon: PanelsTopLeft,
    access: { unit: "career_site.manage" },
  },
  {
    labelKey: "nav.settingsCalendar",
    to: "/settings/calendar",
    testId: "nav-settings-calendar",
    icon: CalendarDays,
  },
  {
    labelKey: "nav.settingsInterviewerPools",
    to: "/settings/interviewer-pools",
    testId: "nav-settings-interviewer-pools",
    icon: UserRoundCheck,
    access: { unit: "scheduling.read" },
  },
  {
    labelKey: "nav.settingsAssessments",
    to: "/settings/assessments",
    testId: "nav-settings-assessments",
    icon: FileSignature,
    access: { unit: "assessments.read" },
  },
  {
    labelKey: "nav.settingsLicense",
    to: "/settings/license",
    testId: "nav-settings-license",
    icon: BadgeCheck,
    access: { org: "license.read" },
  },
];
