import { cn } from "@/lib/utils";

const TONES = [
  "bg-accent text-accent-foreground",
  "bg-ember-subtle text-ember-foreground",
  "bg-info-subtle text-info",
  "bg-secondary text-secondary-foreground",
] as const;

const SIZES = { sm: "size-8 text-xs", md: "size-11 text-sm", lg: "size-18 text-2xl" } as const;

/** The first letter of the first and of the last word: "Ana Maria Souza" gives "AS". */
export function initials(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const first = words[0];
  const last = words.length > 1 ? words.at(-1) : undefined;
  return [first, last]
    .map((word) => (word ? ([...word][0] ?? "") : ""))
    .join("")
    .toLocaleUpperCase();
}

/** The same person always gets the same tone, on every page. */
export function toneIndex(id: string): number {
  let hash = 0;
  for (const character of id) hash = (hash * 31 + (character.codePointAt(0) ?? 0)) >>> 0;
  return hash % TONES.length;
}

/**
 * A person's initials in a tone derived from their ID. Decorative: the name is always written next to
 * it, so the letters come from CSS and never repeat in the accessible name or in copied text. Without
 * a name (masked or erased) it is an empty disc.
 */
export function PersonAvatar({
  id,
  name,
  size = "md",
  className,
}: {
  id: string;
  name: string | null | undefined;
  size?: keyof typeof SIZES;
  className?: string;
}) {
  return (
    <span
      aria-hidden="true"
      data-initials={name ? initials(name) : ""}
      className={cn(
        "font-display inline-flex shrink-0 items-center justify-center rounded-[36%] font-bold tracking-normal select-none before:content-[attr(data-initials)]",
        name ? TONES[toneIndex(id)] : "border-input border border-dashed",
        SIZES[size],
        className,
      )}
    />
  );
}
