/**
 * Keys whose `pt-BR` value may equal the `en-US` value (i18n rule 6).
 * Keep this list short: brand names, the title template, locale endonyms, and acronyms that are
 * the official name of a national identifier.
 */
export const IDENTICAL_TRANSLATION_ALLOWLIST: readonly string[] = [
  // A product name.
  "interviews.scheduling.calendar.provider.microsoft",
  "common.appName",
  "common.titleTemplate",
  "locale.en-US",
  "locale.pt-BR",
  // The US Employer Identification Number and the Brazilian CNPJ are named by their acronyms in both languages.
  "settings.webhooks.title",
  "settings.businessUnits.taxIdKinds.ein",
  "settings.businessUnits.taxIdKinds.cnpj",
  // Messaging brand name.
  "bookingPage.channels.whatsapp",
  // A brand name and an acronym.
  "settings.messaging.kinds.whatsapp",
  "settings.messaging.kinds.sms",
  // LLM provider brand names.
  "settings.ai.providers.anthropic",
  "settings.ai.providers.gemini",
  "settings.ai.providers.ollama",
  // Example values in a placeholder: an address and a domain, not words.
  "settings.sso.form.issuerPlaceholder",
  "settings.sso.form.domainPlaceholder",
];

/**
 * Key prefixes whose `pt-BR` values may equal the `en-US` values: country names, which are proper
 * nouns and often the same in both languages ("Portugal", "Chile"). The bundles take them from
 * CLDR, and `tests/locales.test.ts` checks that both bundles name every country the API knows.
 */
export const IDENTICAL_TRANSLATION_PREFIXES: readonly string[] = ["common.countries."];
