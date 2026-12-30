import type { Step } from "./api";

// Match the server's worst-case SMS budget, including the longest pack footer.
const limits = {
  first_name: 200,
  full_name: 200,
  current_title: 120,
  current_company: 120,
  headline: 200,
  skill: 60,
  job_title: 200,
  organization_name: 120,
  sender_name: 200,
};
export type Fact = keyof typeof limits;
export const facts = Object.keys(limits) as Fact[];
export const tokenPattern = () => /\{([^{}|]+)(?:\|([^{}|]+))?\}/g;
export function smsLength(body: string, origin: string) {
  const contact = Math.max(254, origin.length + "/privacy/".length + 63);
  const footer = 2 + 78 + 120 + 200 + 40 + contact + origin.length + "/outreach/notice#token=".length + 66;
  let length = footer;
  let offset = 0;
  for (const match of body.matchAll(tokenPattern())) {
    length += [...body.slice(offset, match.index)].length;
    const fact = facts.find((item) => item === match[1]);
    length += fact ? limits[fact] : [...match[0]].length;
    offset = match.index + match[0].length;
  }
  return length + [...body.slice(offset)].length;
}
export function newStep(channel: Step["channel"], wait_days: number, id: string = crypto.randomUUID()): Step {
  const base = { id, channel, wait_days };
  if (channel === "whatsapp") return { ...base, whatsapp_template: { name: "", language: "", parameters: [] } };
  return { ...base, body: "", ...(channel === "email" && { subject: "" }) };
}
export function ordered(steps: Step[]) {
  return steps.map((step, index) => ({ ...step, wait_days: index === 0 ? 0 : step.wait_days || 1 }));
}

// Repeated placeholders and parameters are valid. Preserve each occurrence in order.
export function occurrences<T>(values: T[], identify: (value: T) => string) {
  const seen = new Map<string, number>();
  return values.map((value) => {
    const base = identify(value);
    const count = (seen.get(base) ?? 0) + 1;
    seen.set(base, count);
    return { value, key: `${base}:${count}` };
  });
}
