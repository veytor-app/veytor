import "@/styles/app.css";
import { useState } from "react";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { createRoot } from "react-dom/client";
import { I18nextProvider } from "react-i18next";

import type { Check, Enrollment, Schema } from "@/components/outreach/enrollment";
import { EnrollmentDialog } from "@/components/outreach/enrollment-dialog";
import { EnrollmentTimeline } from "@/components/outreach/enrollment-timeline";
import { ApiError } from "@/lib/api-client";
import { i18n } from "@/lib/i18n";

const start = "2027-01-04T12:00:00Z";
const available = { available: true, reason: null };
const check: Check = {
  recipient: available,
  email: available,
  phone: available,
  missing_facts: [],
  recipient_country: "BR",
  recipient_timezone: "America/Sao_Paulo",
  first_send_at: start,
};
const entry: Schema["OutreachTimelineEntry"] = {
  id: "first",
  direction: "outbound",
  channel: "email",
  step_index: 0,
  status: "sent",
  outcome_code: null,
  earliest_at: start,
  send_at: start,
  sent_at: start,
  received_at: null,
  subject: "Introduction",
  body: "Hello Ada\nhttps://example.org/outreach/opt-out#token=private",
  facts_used: [{ placeholder: "full_name", fact: "full_name" }],
  sender_differs: false,
};
const active: Enrollment = {
  id: "one",
  candidate_id: "candidate",
  job_id: "job",
  prospect_id: "prospect",
  recipient_country: "BR",
  recipient_timezone: check.recipient_timezone,
  sequence: { id: "sequence", name: "Introduction" },
  sender: { user_id: "sender", display_name: "Sam Example" },
  status: "active",
  end_reason: null,
  reply_channel: null,
  replied_at: null,
  enrolled_at: start,
  ended_at: null,
  timeline: [
    entry,
    {
      ...entry,
      id: "second",
      step_index: 1,
      channel: "whatsapp",
      status: "skipped",
      outcome_code: "notice_not_given",
      sent_at: null,
      body: "https://example.org/outreach/notice#token=notice-secret",
      facts_used: null,
    },
    {
      ...entry,
      id: "third",
      step_index: 2,
      channel: "sms",
      status: "scheduled",
      sent_at: null,
      body: null,
      facts_used: null,
    },
  ],
};
function ended(reply: boolean): Enrollment {
  return {
    ...active,
    status: reply ? "replied" : "completed",
    end_reason: reply ? null : "cancelled",
    ended_at: start,
    reply_channel: reply ? "email" : null,
    replied_at: reply ? start : null,
    timeline: [
      ...active.timeline.map((item) =>
        item.status === "scheduled"
          ? {
              ...item,
              status: "cancelled" as const,
              outcome_code: reply ? ("replied" as const) : ("cancelled_by_staff" as const),
            }
          : item,
      ),
      ...(reply
        ? [
            {
              ...entry,
              id: "reply",
              direction: "inbound" as const,
              status: "received" as const,
              step_index: null,
              received_at: start,
              sent_at: null,
              send_at: null,
              earliest_at: null,
              sender_differs: true,
              subject: null,
              body: "<b>Thanks</b>\nNext week?",
              facts_used: null,
            },
          ]
        : []),
    ],
  };
}

const params = new URLSearchParams(location.search);
const scenario = params.get("case");
const client = new QueryClient();
let current = active;
function Fixture() {
  const [open, setOpen] = useState(scenario !== "timeline" && scenario !== "projected" && scenario !== "lost-response");
  const [scope, setScope] = useState({ identity: "first", prospect: "ada", sequence: "sequence" });
  const [candidateLocale, setCandidateLocale] = useState<Schema["CandidateLocale"]>(
    params.get("viewer") === "pt-BR" ? "en-US" : "pt-BR",
  );
  const access = {
    identity: scope.identity,
    read: scenario !== "hidden",
    manage: scenario !== "reader",
    piiRead: scenario !== "no-pii",
  };
  const emailOnly = scenario === "email";
  return (
    <main className="mx-auto max-w-xl p-4">
      <EnrollmentDialog
        open={open}
        onClose={() => setOpen(false)}
        access={access}
        prospect={{
          id: scope.prospect,
          name: "Ada Example",
          candidateLocale,
          profileTimezone: scenario === "profile" ? check.recipient_timezone : null,
        }}
        sequence={{
          id: scope.sequence,
          name: "Introduction",
          updated_at: start,
          steps: [
            { channel: "email", wait_days: 0, id: "step" },
            ...(emailOnly ? [] : [{ channel: "sms" as const, wait_days: 1 }]),
          ],
        }}
        check={async (prospect, sequence) => {
          const url = new URL("/check", location.origin);
          url.search = new URLSearchParams({
            prospect,
            sequence,
            identity: scope.identity,
            candidateLocale,
          }).toString();
          await fetch(url);
          if (scenario === "blocked")
            return {
              ...check,
              recipient: { available: false, reason: "unavailable" },
              email: { available: false, reason: "no_address" },
              phone: { available: false, reason: "enrolled_elsewhere" },
              first_send_at: null,
              missing_facts: [{ step_id: "step", placeholder: "skill" }],
            };
          return emailOnly ? { ...check, phone: null } : check;
        }}
        enroll={async (_, request) => {
          await fetch("/enroll", { method: "POST", body: JSON.stringify(request) });
          if (scenario === "disabled")
            throw new ApiError({
              status: 409,
              type: "urn:talvoro:problem:outreach-sending-disabled",
              title: "Disabled",
            });
          return active;
        }}
        onEnrolled={() => setOpen(false)}
      />
      <EnrollmentTimeline
        access={access}
        enrollmentId="one"
        read={async (_, options) => {
          const snapshot = current;
          const response = await fetch("/read", options);
          if (scenario === "projected") return response.json();
          if (options.headers && scenario === "timeline") current = ended(true);
          return scenario === "lost-response" ? snapshot : current;
        }}
        cancel={async () => {
          // The server commits after the poll takes its snapshot, then loses the response.
          try {
            if (scenario === "lost-response") await fetch("/cancel", { method: "POST" });
          } finally {
            current = ended(false);
          }
          return current;
        }}
      />
      <button
        type="button"
        data-testid="change"
        onClick={() => {
          const change = params.get("change");
          if (change === "locale") setCandidateLocale(candidateLocale === "pt-BR" ? "en-US" : "pt-BR");
          else setScope({ ...scope, [change ?? "identity"]: "next" });
        }}
      >
        Change
      </button>
    </main>
  );
}

document.documentElement.classList.toggle("dark", params.get("theme") === "dark");
const root = document.getElementById("root");
if (!root) throw new Error("Missing root");
createRoot(root).render(
  <I18nextProvider i18n={i18n}>
    <QueryClientProvider client={client}>
      <Fixture />
    </QueryClientProvider>
  </I18nextProvider>,
);
