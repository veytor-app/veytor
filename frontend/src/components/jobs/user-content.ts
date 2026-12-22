/**
 * Values from the organization's data or the API (titles, cities, codes, amounts as typed): not app
 * copy from a locale bundle, so the browser does not translate them and the E2E string audit skips
 * them. The contrast audit still checks them.
 */
export const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/** The newline convention used by textareas and displayed job text. */
export function normalizeLineEndings(text: string): string {
  return text.replace(/\r\n?/g, "\n");
}
