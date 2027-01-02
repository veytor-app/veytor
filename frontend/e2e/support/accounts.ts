/**
 * The E2E accounts. `global-setup.ts` creates one organization per Playwright project with the
 * API's `bootstrap` command, so projects that run in parallel never share login throttling
 * counters (spec §7.3): one project's wrong-password scenario cannot lock another project out.
 *
 * The password exists only in the dedicated E2E test database. A remote run (`target.ts`) signs in
 * to an existing account instead, whose names it reads from the API.
 */
export const E2E_PASSWORD = "e2e-owner-password-0001";

export type E2eAccount = {
  organizationSlug: string;
  /** `null` when only the API knows it (a remote target). */
  organizationName: string | null;
  email: string;
  /** `null` when only the API knows it (a remote target). */
  displayName: string | null;
  password: string;
};

/** An account the E2E run creates itself, so every value is known. */
export type BootstrapAccount = E2eAccount & { organizationName: string; displayName: string };

/** The account of a project such as `pt-BR-dark`: organization `e2e-pt-br-dark`. */
export function accountFor(projectName: string): BootstrapAccount {
  const slug = `e2e-${projectName.toLowerCase().replace(/[^a-z0-9]+/g, "-")}`;
  return {
    organizationSlug: slug,
    organizationName: `Acme Hiring ${projectName}`,
    email: `owner@${slug}.example.com`,
    displayName: "Ada Lovelace",
    password: E2E_PASSWORD,
  };
}

/**
 * The owner of a second organization of the same project (`e2e-pt-br-dark-other`), for the
 * isolation scenarios between organizations (spec §11 S7 AC 5).
 */
export function otherAccountFor(projectName: string): BootstrapAccount {
  const account = accountFor(projectName);
  const slug = `${account.organizationSlug}-other`;
  return {
    organizationSlug: slug,
    organizationName: `Globex Talent ${projectName}`,
    email: `owner@${slug}.example.com`,
    displayName: "Grace Hopper",
    password: E2E_PASSWORD,
  };
}

/** The owner of the organization whose provider settings the credentials scenarios change. */
export function llmCredentialsAccountFor(projectName: string): BootstrapAccount {
  const account = accountFor(projectName);
  const slug = `${account.organizationSlug}-llm-settings`;
  return {
    ...account,
    organizationSlug: slug,
    organizationName: `Stark Talent ${projectName}`,
    email: `owner@${slug}.example.com`,
  };
}

/**
 * The owner of an organization for the Enterprise Edition scenarios of a project
 * (`e2e-pt-br-dark-ee`), served by the Enterprise API (`editions.ts`). It lives in the same test
 * database as the others; only the scenarios that sign in through the Enterprise origin use it.
 */
export function enterpriseAccountFor(projectName: string): BootstrapAccount {
  const account = accountFor(projectName);
  const slug = `${account.organizationSlug}-ee`;
  return {
    organizationSlug: slug,
    organizationName: `Initech Staffing ${projectName}`,
    email: `owner@${slug}.example.com`,
    displayName: "Katherine Johnson",
    password: E2E_PASSWORD,
  };
}

/**
 * The owner of the Enterprise organization of the AI interview journey (`…-ee-interview`). Only it
 * gets the fake AI provider (`global-setup.ts`): the other Enterprise organizations stay "not
 * configured".
 */
export function interviewAccountFor(projectName: string): BootstrapAccount {
  return licenseStateAccountFor(projectName, "interview", "Soylent Hiring");
}

/**
 * The owner of the organization whose single sign-on configuration the SSO scenarios change
 * (`e2e-pt-br-dark-sso`), served by the Enterprise API. It has its own organization because the
 * configuration belongs to the organization, and the SSO scenarios of a project run one after another.
 */
export function ssoAccountFor(projectName: string): BootstrapAccount {
  const account = accountFor(projectName);
  const slug = `${account.organizationSlug}-sso`;
  return {
    organizationSlug: slug,
    organizationName: `Umbrella Recruiting ${projectName}`,
    email: `owner@${slug}.example.com`,
    displayName: "Margaret Hamilton",
    password: E2E_PASSWORD,
  };
}

/** The owner of an Enterprise organization whose license has expired (`e2e-pt-br-dark-ee-expired`). */
export function expiredLicenseAccountFor(projectName: string): BootstrapAccount {
  return licenseStateAccountFor(projectName, "expired", "Vandelay Staffing");
}

/** The owner of an Enterprise organization licensed without `white_label_rpo` (`…-ee-no-rpo`). */
export function noWhiteLabelAccountFor(projectName: string): BootstrapAccount {
  return licenseStateAccountFor(projectName, "no-rpo", "Hooli Talent");
}

function licenseStateAccountFor(projectName: string, state: string, name: string): BootstrapAccount {
  const account = enterpriseAccountFor(projectName);
  const slug = `${account.organizationSlug}-${state}`;
  return {
    ...account,
    organizationSlug: slug,
    organizationName: `${name} ${projectName}`,
    email: `owner@${slug}.example.com`,
  };
}

/**
 * The owner of the organization the dashboard scenario fills (`e2e-pt-br-dark-analytics`): nothing
 * else writes to it, so every number of its dashboards is known.
 */
export function analyticsAccountFor(projectName: string): BootstrapAccount {
  const account = accountFor(projectName);
  const slug = `${account.organizationSlug}-analytics`;
  return {
    ...account,
    organizationSlug: slug,
    organizationName: `Wayne Recruiting ${projectName}`,
    email: `owner@${slug}.example.com`,
  };
}

/** The organizations of a phone project, which each edition's phone server owns. */
export function phoneAccountsFor(projectName: string): BootstrapAccount[] {
  return [
    accountFor(projectName),
    otherAccountFor(projectName),
    accountFor(`check-${projectName}`),
    accountFor(`ceiling-${projectName}`),
  ];
}

/**
 * The owner of the organization that applicants apply to by phone: the only organization of a
 * browser project with a code channel, so every other journey still sees none.
 */
export function phoneApplyAccountFor(projectName: string): BootstrapAccount {
  return accountFor(`apply-phone-${projectName}`);
}

/** The owner of the organization whose WhatsApp account the screening scenarios set up. */
export function screeningAccountFor(projectName: string): BootstrapAccount {
  return accountFor(`screening-${projectName}`);
}
