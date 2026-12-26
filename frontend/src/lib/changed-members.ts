/**
 * The body of a `PATCH` form: only the members that differ from the record the edit started from, so
 * a colleague's change to another member survives (the API keeps a member that is left out).
 */

/** When any member of `when` differs, every member of `send` goes: the API validates them together. */
export type MemberGroup<Body> = { when: readonly (keyof Body)[]; send: readonly (keyof Body)[] };

/**
 * `before` and `next` are built from the form's starting and current values by the same function.
 * `resend` names members that go even when they match `before`: an earlier save may have stored
 * other values for them.
 */
export function changedMembers<Body extends object>(
  before: Body,
  next: Body,
  groups: readonly MemberGroup<Body>[] = [],
  resend: ReadonlySet<keyof Body> = new Set(),
): Partial<Body> {
  const differs = (name: keyof Body) => JSON.stringify(before[name]) !== JSON.stringify(next[name]);
  const names = new Set<keyof Body>(
    (Object.keys(next) as (keyof Body)[]).filter((name) => differs(name) || resend.has(name)),
  );
  for (const { when, send } of groups) {
    if (when.some((name) => names.has(name) || differs(name))) {
      for (const name of send) names.add(name);
    }
  }
  return Object.fromEntries(Object.entries(next).filter(([name]) => names.has(name as keyof Body))) as Partial<Body>;
}
