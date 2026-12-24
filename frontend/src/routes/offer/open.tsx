import { createFileRoute } from "@tanstack/react-router";

import { CandidateOfferPage } from "@/components/offer-page/candidate-offer-page";

// The token is in the URL fragment, which the page reads itself (`link-token.ts`).
export const Route = createFileRoute("/offer/open")({
  component: CandidateOfferPage,
});
