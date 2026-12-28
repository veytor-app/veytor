import type { components } from "@/lib/api-types.gen";

type Searchable = Pick<components["schemas"]["PublicJobSummaryBody"], "title" | "department" | "workplace_type"> & {
  location: Pick<components["schemas"]["LocationBody"], "city">;
};

/** Case and accents do not matter to the search. */
const fold = (text: string) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();

/** The jobs whose title, department or city has every word of the search, of one workplace type if given. */
export function searchRoles<Job extends Searchable>(jobs: Job[], search: string, workplaceType: string): Job[] {
  const words = fold(search).split(/\s+/).filter(Boolean);
  return jobs.filter((job) => {
    if (workplaceType && job.workplace_type !== workplaceType) return false;
    const text = fold([job.title, job.department, job.location.city].filter(Boolean).join(" "));
    return words.every((word) => text.includes(word));
  });
}
