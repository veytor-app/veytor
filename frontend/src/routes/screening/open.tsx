import { createFileRoute } from "@tanstack/react-router";

import { CandidateScreeningPage } from "@/components/screening-page/candidate-screening-page";

// The token is in the URL fragment, which the page reads itself (`link-token.ts`).
export const Route = createFileRoute("/screening/open")({
  component: CandidateScreeningPage,
});
