import type { components } from "./api-types.gen";

type Palette = components["schemas"]["CareerSitePalette"];

/**
 * The server's brand color rule (`career_site/theme.rs`), so that the preview of an unsaved color matches what a save
 * stores: the color stays when it has 4.5:1 on the surface, else its OKLab lightness moves until it does.
 */
export function resolvePalette(brand: string, mode: "light" | "dark", surface: string): Palette | null {
  const input = parse(brand);
  const background = parse(surface);
  if (!input || !background) return null;
  const rgb = input.map(linear) as Rgb;
  for (let step = 0; step <= 100; step++) {
    const candidate = step === 0 ? input : shift(rgb, step * (mode === "light" ? -0.01 : 0.01));
    const [a, b] = [luminance(candidate), luminance(background)];
    if ((Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05) >= 4.5) {
      const hex = candidate.map((channel) => channel.toString(16).padStart(2, "0")).join("");
      return { primary: step === 0 ? brand : `#${hex.toUpperCase()}`, on_primary: surface, adjusted: step !== 0 };
    }
  }
  return null;
}

type Rgb = [number, number, number];

function parse(color: string): Rgb | null {
  const match = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(color);
  return match ? (match.slice(1).map((pair) => Number.parseInt(pair, 16)) as Rgb) : null;
}

function linear(channel: number) {
  const c = channel / 255;
  return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
}

function luminance([r, g, b]: Rgb) {
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
}

function encode(channel: number) {
  const c = Math.min(1, Math.max(0, channel));
  return Math.round(255 * (c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055));
}

function shift([r, g, b]: Rgb, delta: number): Rgb {
  const l = (Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b) + delta) ** 3;
  const m = (Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b) + delta) ** 3;
  const s = (Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b) + delta) ** 3;
  return [
    encode(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
    encode(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
    encode(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
  ];
}
