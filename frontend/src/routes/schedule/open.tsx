import { createFileRoute } from "@tanstack/react-router";

import { CandidateBookingPage } from "@/components/booking-page/candidate-booking-page";

// The token is in the URL fragment, which the page reads itself (`link-token.ts`).
export const Route = createFileRoute("/schedule/open")({
  component: CandidateBookingPage,
});
