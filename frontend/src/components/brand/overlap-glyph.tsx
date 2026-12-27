import { cn } from "@/lib/utils";

const RADIUS = 5;
const CENTER = 8;

/**
 * The match glyph: two discs, the person and the role, that overlap more as the score rises. It
 * repeats the logo's idea at the size of a line of text. Decorative: the score is always next to it.
 */
export function OverlapGlyph({ score, className }: { score: number; className?: string }) {
  const share = Math.min(1, Math.max(0, score / 100));
  // Two discs that only touch at 0, and are almost one at 100.
  const offset = RADIUS * (1 - share * 0.86);
  const left = CENTER + 3 - offset;
  const right = CENTER + 3 + offset;
  const half = Math.sqrt(RADIUS ** 2 - offset ** 2);
  const middle = CENTER + 3;
  return (
    <svg viewBox="0 2 22 12" aria-hidden="true" className={cn("h-3! w-5.5! shrink-0 overflow-visible", className)}>
      <circle cx={left} cy={CENTER} r={RADIUS} className="fill-person" />
      <circle cx={right} cy={CENTER} r={RADIUS} className="fill-role" />
      <path
        d={`M${middle} ${CENTER - half}A${RADIUS} ${RADIUS} 0 0 1 ${middle} ${CENTER + half}A${RADIUS} ${RADIUS} 0 0 1 ${middle} ${CENTER - half}Z`}
        className="fill-foreground"
      />
    </svg>
  );
}
