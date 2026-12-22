import { expect, test } from "vitest";

import {
  erasureOutcome,
  identityCheckBody,
  matchesStaffExport,
  recordedRequestBody,
  withdrawalBody,
} from "./recorded-request";

const seen = { phone: "+12025550111", phone_revision: 7 };
const receipt = { received_on: "2026-01-20", received_via: "phone_call", identity_checked: true };

function request() {
  const form = new FormData();
  form.set("received_on", receipt.received_on);
  form.set("received_via", receipt.received_via);
  form.set("kind", "human_review");
  form.set("ai_audit_entry_id", "evaluation");
  form.set("identity_checked", "on");
  form.set("phone_checked", "on");
  return form;
}

test("both records require an explicit identity check independent of phone possession", () => {
  const form = request();
  form.delete("identity_checked");
  expect(withdrawalBody(form)).toBeNull();
  expect(recordedRequestBody(form, seen)).toBeNull();
});

test("withdrawal includes only receipt and identity, even with request fields present", () => {
  expect(withdrawalBody(request())).toStrictEqual(receipt);
});

test("a checked phone uses the displayed revision and requires a phone", () => {
  const form = request();
  expect(recordedRequestBody(form, seen)).toStrictEqual({
    ...receipt,
    kind: "human_review",
    ai_audit_entry_id: "evaluation",
    phone_checked: true,
    phone_revision: 7,
  });
  expect(recordedRequestBody(form, { ...seen, phone: null })).toBeNull();
});

test.each(["export", "erasure", "dispute"])("%s excludes prior evaluation and unchecked phone", (kind) => {
  const form = request();
  form.set("kind", kind);
  form.set("message", "  Details  ");
  form.delete("phone_checked");
  expect(recordedRequestBody(form, seen)).toStrictEqual({ ...receipt, kind, message: "Details" });
});

test("a waiting request needs a fresh identity statement and a separate phone check", () => {
  const form = new FormData();
  form.set("received_via", "in_person");
  form.set("phone_checked", "on");
  expect(identityCheckBody(form, seen)).toBeNull();
  form.set("identity_checked", "on");
  expect(identityCheckBody(form, seen)).toEqual({
    identity_checked: true,
    received_via: "in_person",
    phone_checked: true,
    phone_revision: 7,
  });
  expect(identityCheckBody(form, { ...seen, phone: null })).toBeNull();
  form.delete("phone_checked");
  expect(identityCheckBody(form, seen)).toEqual({ identity_checked: true, received_via: "in_person" });
  form.delete("received_via");
  expect(identityCheckBody(form, seen)).toBeNull();
});

test("staff downloads require a matching document, unit and candidate", () => {
  const file = { format: "talvoro.candidate-export", candidate: { id: "person", business_unit_id: "unit" } };
  const target = { candidate_id: "person", business_unit_id: "unit" };
  expect(matchesStaffExport(file, target)).toBe(true);
  expect(matchesStaffExport({ ...file, format: "other" }, target)).toBe(false);
  expect(matchesStaffExport(file, { ...target, candidate_id: "other" })).toBe(false);
  expect(matchesStaffExport(file, { ...target, business_unit_id: "other" })).toBe(false);
});

test("only the selected erasure receipt can confirm completion or a legal hold", () => {
  for (const status of ["completed", "scheduled"] as const) {
    const result = { request_id: "record", status };
    expect(erasureOutcome(result, "record")).toBe(status);
    expect(erasureOutcome(result, "other")).toBe("uncertain");
  }
});
