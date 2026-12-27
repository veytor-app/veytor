import { cn } from "@/lib/utils";

/**
 * The brand's large illustration: the two ribbons of the logo slide in and overlap. The animation is
 * defined in `tokens.css` and stops for people who ask for reduced motion.
 */
export function OverlapArt({ className }: { className?: string }) {
  return (
    <svg viewBox="5 11 54 42" aria-hidden="true" className={cn("overflow-visible", className)}>
      <path d="M5 11H23L41 53H23Z" className="meet-left fill-person" />
      <path d="M59 11H41L23 53H41Z" className="meet-right fill-role" />
      <path d="M32 32L41 53H23Z" className="meet-lens fill-ink-foreground" />
    </svg>
  );
}
