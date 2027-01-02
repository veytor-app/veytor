/**
 * The WhatsApp stand-in of the screening journeys (`ats-channel-inspector`): synthetic provider
 * accounts, because a provider account belongs to one organization. Each Playwright project has one
 * for the candidate's page (index 0 to 3) and one for the account settings (4 to 7).
 */

export const INSPECTOR_ACCOUNTS = 8;

export const inspectorEnvironment = {
  INSPECTOR_ACCOUNTS: String(INSPECTOR_ACCOUNTS),
  INSPECTOR_PHONE_NUMBER_ID: "7100",
  INSPECTOR_BUSINESS_ACCOUNT_ID: "7200",
  INSPECTOR_ACCESS_TOKEN: "e2e-access-token-",
  INSPECTOR_APP_SECRET: "e2e-app-secret-",
} as const;

export function inspectorAccount(index: number) {
  return {
    phoneNumberId: `${inspectorEnvironment.INSPECTOR_PHONE_NUMBER_ID}${index}`,
    businessAccountId: `${inspectorEnvironment.INSPECTOR_BUSINESS_ACCOUNT_ID}${index}`,
    accessToken: `${inspectorEnvironment.INSPECTOR_ACCESS_TOKEN}${index}`,
    appSecret: `${inspectorEnvironment.INSPECTOR_APP_SECRET}${index}`,
  };
}
