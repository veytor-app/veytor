const UNSAFE = /[<>&\u2028\u2029]/g;

/**
 * JSON for a `<script type="application/ld+json">` element (career site spec §7.7): the characters
 * that could close the element or open a comment are written as `\u` sequences, which parse back to
 * the same values.
 */
export function jsonLd(value: unknown): string {
  return JSON.stringify(value).replace(UNSAFE, (char) => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`);
}
