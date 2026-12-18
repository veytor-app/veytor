import { createFileRoute } from "@tanstack/react-router";

import { ReviewRequestPage } from "@/components/privacy/review-request-page";

export const Route = createFileRoute("/privacy/$organizationSlug/requests/new")({
  staticData: { page: { titleKey: "privacy.review.title" } },
  component: ReviewRequestPage,
});
