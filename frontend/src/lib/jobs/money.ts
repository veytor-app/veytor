/**
 * Salary amounts (job requisitions spec §4 "Money", §9 S5 AC 2). The API stores an integer number of
 * minor units of the job's currency; people type and read major units. Every conversion here works
 * on decimal strings and `bigint`, never on floating point, so `0.29` BRL is exactly `29` cents.
 */

/** The largest amount a salary bound may have, in minor units (spec §5.1). */
export const MAX_SALARY_MINOR_UNITS = 100_000_000_000n;

/** Why a typed amount is not an amount. */
export type AmountError = "format" | "too_many_decimals";

export type ParsedAmount = { ok: true; minorUnits: bigint } | { ok: false; error: AmountError };

/** Digits, optionally one decimal separator (`.` or `,`) and more digits. No sign, no grouping. */
const AMOUNT = /^(\d+)(?:[.,](\d*))?$/;

/**
 * A major-unit amount typed by a person, as minor units of a currency with `exponent` decimals:
 * `"8000"` and `"8000.50"` with exponent 2 are `800000n` and `800050n`. Either `.` or `,` separates
 * the decimals, so `"8000,50"` reads the same in every locale. Grouping separators are not accepted:
 * the decimals are counted as typed, zeros included, so `"8.000"` and `"8,000"` (eight thousand,
 * written with a thousands separator) have more decimals than BRL or USD and are refused as a
 * `format` error, whose message asks for no thousands separators, never read as eight. With exponent 0, `"1.0"` is refused the same way and `"500000."` is accepted.
 */
export function parseAmount(input: string, exponent: number): ParsedAmount {
  const match = AMOUNT.exec(input.trim());
  if (!match) {
    return { ok: false, error: "format" };
  }
  const [, whole = "", fraction = ""] = match;
  if (fraction.length > exponent) {
    // `1,000` is one thousand to one reader and one to another: ask for it without the separator.
    const grouped = fraction.length === 3 && /^[1-9]\d{0,2}$/.test(whole);
    return { ok: false, error: grouped ? "format" : "too_many_decimals" };
  }
  return { ok: true, minorUnits: BigInt(whole + fraction.padEnd(exponent, "0")) };
}

/**
 * Minor units as the decimal string of the major-unit amount, with exactly `exponent` decimals:
 * `800050` with exponent 2 is `"8000.50"`. `Intl.NumberFormat` and the editor's input take it as is.
 */
export function minorToDecimal(minorUnits: bigint | number, exponent: number): string {
  const value = BigInt(minorUnits);
  const negative = value < 0n;
  const digits = (negative ? -value : value).toString().padStart(exponent + 1, "0");
  const whole = digits.slice(0, digits.length - exponent);
  const fraction = digits.slice(digits.length - exponent);
  return `${negative ? "-" : ""}${whole}${exponent > 0 ? `.${fraction}` : ""}`;
}

/**
 * The editor's text for a stored amount: a whole amount without decimals, any other with all the
 * currency's decimals, so `800000` BRL shows as `8000` and `800050` as `8000.50`.
 */
export function minorToInput(minorUnits: bigint | number, exponent: number): string {
  const decimal = minorToDecimal(minorUnits, exponent);
  return decimal.replace(/\.0+$/, "");
}

/** A JSON-safe number of minor units, which the API takes as an `int64`. */
export function toApiMinorUnits(minorUnits: bigint): number {
  // Every amount the API accepts is far below 2^53, so the conversion is exact; a larger one is
  // still sent exactly as far as `Number` can, and the API answers `salary.out_of_range`.
  return Number(minorUnits);
}

type DecimalString = `${number}`;

/**
 * A salary range formatted with `Intl` in the UI locale and the job's currency, with as many
 * decimals as the currency's exponent: `R$ 8.000,00 – R$ 12.000,00` in `pt-BR`. Equal bounds are
 * one amount (a fixed pay).
 */
export function formatSalaryRange(
  locale: string,
  salary: { min_cents: number; max_cents: number; currency: string },
  exponent: number,
): string {
  const format = new Intl.NumberFormat(locale, {
    style: "currency",
    currency: salary.currency,
    minimumFractionDigits: exponent,
    maximumFractionDigits: exponent,
  });
  const min = minorToDecimal(salary.min_cents, exponent) as DecimalString;
  const max = minorToDecimal(salary.max_cents, exponent) as DecimalString;
  return salary.min_cents === salary.max_cents ? format.format(min) : format.formatRange(min, max);
}
