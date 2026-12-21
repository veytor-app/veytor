import type { components } from "./api-types.gen";
import type { Candidate } from "./candidates";

function field(form: FormData, name: string) {
  const value = form.get(name);
  return typeof value === "string" ? value.trim() : "";
}

export function withdrawalBody(form: FormData): components["schemas"]["RecordWithdrawal"] | null {
  const received_on = field(form, "received_on");
  const received_via = field(form, "received_via");
  if (form.get("identity_checked") !== "on" || !received_on || !received_via) return null;
  return { received_on, received_via, identity_checked: true };
}

// Use the candidate shown when the form opened, even if a refetch has since replaced the phone.
export function recordedRequestBody(
  form: FormData,
  seen: Pick<Candidate, "phone" | "phone_revision">,
): components["schemas"]["RecordRequest"] | null {
  const receipt = withdrawalBody(form);
  const kind = field(form, "kind");
  if (!receipt || !["export", "erasure", "human_review", "dispute"].includes(kind)) return null;
  const evaluation = field(form, "ai_audit_entry_id");
  const message = field(form, "message");
  const checked = form.get("phone_checked") === "on";
  if (checked && !seen.phone) return null;
  return {
    ...receipt,
    kind,
    ...(message && { message }),
    ...(kind === "human_review" && evaluation && { ai_audit_entry_id: evaluation }),
    ...(checked && { phone_checked: true, phone_revision: seen.phone_revision }),
  };
}

export function identityCheckBody(
  form: FormData,
  seen: Pick<Candidate, "phone" | "phone_revision">,
): components["schemas"]["IdentityCheck"] | null {
  const received_via = field(form, "received_via");
  const checked = form.get("phone_checked") === "on";
  if (form.get("identity_checked") !== "on" || !received_via || (checked && !seen.phone)) return null;
  return {
    identity_checked: true,
    received_via,
    ...(checked && { phone_checked: true, phone_revision: seen.phone_revision }),
  };
}
