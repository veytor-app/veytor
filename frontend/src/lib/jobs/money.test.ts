import { describe, expect, it } from "vitest";

import { formatSalaryRange, minorToDecimal, minorToInput, parseAmount, toApiMinorUnits } from "./money";
import { CURRENCY_CODES, currencyExponent, subdivisionsOf, tableRows } from "./reference-data";

describe("parseAmount", () => {
  it("reads major units as exact minor units, never through floating point", () => {
    expect(parseAmount("8000", 2)).toEqual({ ok: true, minorUnits: 800_000n });
    expect(parseAmount("8000.5", 2)).toEqual({ ok: true, minorUnits: 800_050n });
    expect(parseAmount("8000,50", 2)).toEqual({ ok: true, minorUnits: 800_050n });
    // 0.29 * 100 is 28.999999999999996 in floating point.
    expect(parseAmount("0.29", 2)).toEqual({ ok: true, minorUnits: 29n });
    expect(parseAmount("1.15", 2)).toEqual({ ok: true, minorUnits: 115n });
    expect(parseAmount(" 12000 ", 2)).toEqual({ ok: true, minorUnits: 1_200_000n });
    expect(parseAmount("90071992547409.93", 2)).toEqual({ ok: true, minorUnits: 9_007_199_254_740_993n });
  });

  it("follows the currency's exponent", () => {
    expect(parseAmount("500000", 0)).toEqual({ ok: true, minorUnits: 500_000n });
    expect(parseAmount("500000.", 0)).toEqual({ ok: true, minorUnits: 500_000n });
    expect(parseAmount("1.5", 0)).toEqual({ ok: false, error: "too_many_decimals" });
    expect(parseAmount("1.234", 3)).toEqual({ ok: true, minorUnits: 1_234n });
    expect(parseAmount("1.2345", 3)).toEqual({ ok: false, error: "too_many_decimals" });
    expect(parseAmount("7.50", 2)).toEqual({ ok: true, minorUnits: 750n });
  });

  it("counts the decimals as typed, so a thousands separator is never read as a decimal one", () => {
    // Eight thousand written with a thousands separator, as pt-BR (`8.000`) or en-US (`8,000`) writes it.
    // The message for `format` asks to type the amount without thousands separators.
    for (const input of ["1,000", "8.000", "8,000", "8.100", "7.500", "12.000"]) {
      expect(parseAmount(input, 2)).toEqual({ ok: false, error: "format" });
    }
    for (const input of ["8000.000", "0.125"]) {
      expect(parseAmount(input, 2)).toEqual({ ok: false, error: "too_many_decimals" });
    }
    // With exponent 0, every typed decimal is one too many, zero or not; a bare separator has none.
    expect(parseAmount("1.0", 0)).toEqual({ ok: false, error: "too_many_decimals" });
    for (const input of ["8.000", "8,000"]) {
      expect(parseAmount(input, 0)).toEqual({ ok: false, error: "format" });
    }
    expect(parseAmount("8.", 0)).toEqual({ ok: true, minorUnits: 8n });
    // Exponent 3: three decimals are the currency's own; four are one too many.
    expect(parseAmount("8.000", 3)).toEqual({ ok: true, minorUnits: 8_000n });
    expect(parseAmount("8,000", 3)).toEqual({ ok: true, minorUnits: 8_000n });
    expect(parseAmount("8.0000", 3)).toEqual({ ok: false, error: "too_many_decimals" });
  });

  it("refuses anything that is not a plain amount", () => {
    for (const input of ["", " ", "-5", "+5", "1e3", "8.000,00", "1 000", "abc", ".5", "R$ 10", "Infinity"]) {
      expect(parseAmount(input, 2)).toEqual({ ok: false, error: "format" });
    }
  });
});

describe("minor units back to text", () => {
  it("writes exactly the exponent's decimals", () => {
    expect(minorToDecimal(800_050, 2)).toBe("8000.50");
    expect(minorToDecimal(5, 2)).toBe("0.05");
    expect(minorToDecimal(0, 2)).toBe("0.00");
    expect(minorToDecimal(500_000, 0)).toBe("500000");
    expect(minorToDecimal(1_234n, 3)).toBe("1.234");
  });

  it("gives the editor a whole amount without decimals, any other with all of them", () => {
    expect(minorToInput(800_000, 2)).toBe("8000");
    expect(minorToInput(800_050, 2)).toBe("8000.50");
    expect(minorToInput(800_005, 2)).toBe("8000.05");
    expect(minorToInput(500_000, 0)).toBe("500000");
    for (const [minor, exponent] of [
      [123_456_789, 2],
      [100, 2],
      [7, 3],
      [42, 0],
    ] as const) {
      expect(parseAmount(minorToInput(minor, exponent), exponent)).toEqual({ ok: true, minorUnits: BigInt(minor) });
    }
  });

  it("sends the API an int64 number", () => {
    expect(toApiMinorUnits(800_000n)).toBe(800_000);
  });
});

describe("formatSalaryRange", () => {
  it("formats a range with Intl in the UI locale and the job's currency", () => {
    const salary = { min_cents: 800_000, max_cents: 1_200_000, currency: "BRL" };
    expect(formatSalaryRange("pt-BR", salary, 2)).toBe(
      new Intl.NumberFormat("pt-BR", { style: "currency", currency: "BRL" }).formatRange(8000, 12000),
    );
    expect(formatSalaryRange("en-US", salary, 2)).toBe(
      new Intl.NumberFormat("en-US", { style: "currency", currency: "BRL" }).formatRange(8000, 12000),
    );
    expect(formatSalaryRange("pt-BR", salary, 2)).not.toBe(formatSalaryRange("en-US", salary, 2));
  });

  it("shows a fixed pay as one amount, with the currency's own decimals", () => {
    expect(formatSalaryRange("en-US", { min_cents: 500_000, max_cents: 500_000, currency: "JPY" }, 0)).toBe(
      new Intl.NumberFormat("en-US", { style: "currency", currency: "JPY" }).format(500_000),
    );
    expect(formatSalaryRange("en-US", { min_cents: 1_234, max_cents: 1_234, currency: "KWD" }, 3)).toBe(
      new Intl.NumberFormat("en-US", { style: "currency", currency: "KWD", minimumFractionDigits: 3 }).format(1.234),
    );
  });
});

describe("reference data (spec §5.5)", () => {
  it("reads the committed currency table with its exponents", () => {
    expect(currencyExponent("BRL")).toBe(2);
    expect(currencyExponent("USD")).toBe(2);
    expect(currencyExponent("JPY")).toBe(0);
    expect(currencyExponent("KWD")).toBe(3);
    expect(currencyExponent("XXX")).toBeUndefined();
    expect(CURRENCY_CODES.length).toBeGreaterThan(150);
    expect(CURRENCY_CODES.every((code) => /^[A-Z]{3}$/.test(code))).toBe(true);
    expect(CURRENCY_CODES).toEqual(CURRENCY_CODES.toSorted());
  });

  it("lists each country's subdivisions, and none for a country without them", () => {
    expect(subdivisionsOf("BR")).toHaveLength(27);
    expect(subdivisionsOf("BR")).toContain("BR-SP");
    expect(subdivisionsOf("US")).toContain("US-CO");
    expect(subdivisionsOf("DE")).toContain("DE-BY");
    expect(subdivisionsOf("DE").every((code) => code.startsWith("DE-"))).toBe(true);
    expect(subdivisionsOf("JP")).toEqual([]);
  });

  it("skips comments and blank lines", () => {
    expect(tableRows("# a comment\n\nBRL\t2\n  \nJPY\t0\n")).toEqual([
      ["BRL", "2"],
      ["JPY", "0"],
    ]);
  });
});
