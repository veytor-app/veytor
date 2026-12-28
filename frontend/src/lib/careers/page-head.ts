/**
 * The head values of a public careers page (ADR 0025 §3). The API puts the same values into the
 * HTML it serves, so both sides build them with the same rules and hold the same test cases.
 */
export type PageHead = {
  title: string;
  description?: string;
  image?: string;
  url?: string;
  canonical?: string;
  alternates?: { hrefLang: string; href: string }[];
};

const DESCRIPTION_LIMIT = 160;

/** The first 160 characters of a plain text, cut at a word boundary. */
export function excerpt(text: string): string {
  const plain = text.replace(/^- /gm, "").replace(/\s+/g, " ").trim();
  // Code points, as the server counts them: a cut never splits a character.
  const characters = Array.from(plain);
  if (characters.length <= DESCRIPTION_LIMIT) return plain;
  const window = characters.slice(0, DESCRIPTION_LIMIT + 1).join("");
  const space = window.lastIndexOf(" ");
  return space > 0 ? window.slice(0, space) : characters.slice(0, DESCRIPTION_LIMIT).join("");
}

export function jobPageHead(job: { title: string; unit: string; description: string }): PageHead {
  return { title: `${job.title} - ${job.unit}`, description: excerpt(job.description) || undefined };
}

/** A site page and an organization page are titled with their display name. */
export function namedPageHead(name: string, text = ""): PageHead {
  return { title: name, description: excerpt(text) || undefined };
}

/** The route `head` entries of a page. Entries given here replace the app's own of the same name. */
export function headEntries(head: PageHead | undefined) {
  if (!head) return {};
  const { title, description, image, url, canonical, alternates = [] } = head;
  return {
    meta: [
      { title },
      { property: "og:title", content: title },
      ...(description
        ? [
            { name: "description", content: description },
            { property: "og:description", content: description },
          ]
        : []),
      ...(image ? [{ property: "og:image", content: image }] : []),
      ...(url ? [{ property: "og:url", content: url }] : []),
    ],
    links: [
      ...(canonical ? [{ rel: "canonical", href: canonical }] : []),
      ...alternates.map((alternate) => ({ rel: "alternate", ...alternate })),
    ],
  };
}
