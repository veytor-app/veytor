import { createFileRoute } from "@tanstack/react-router";

import { ReviewRequestPage } from "@/components/privacy/review-request-page";

export const Route = createFileRoute("/privacy/$organizationSlug/requests/new")({
  staticData: { page: { titleKey: "privacy.review.title" } },
  component: ReviewRequestPage,
  // The evaluation a review is asked for, when the link comes from an application.
  validateSearch: (search: Record<string, unknown>): { evaluation?: string } =>
    typeof search.evaluation === "string" ? { evaluation: search.evaluation } : {},
});
