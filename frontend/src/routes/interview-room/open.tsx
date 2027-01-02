import { createFileRoute } from "@tanstack/react-router";

import { InterviewRoomEntry } from "@/components/interview-room/entry";

export const Route = createFileRoute("/interview-room/open")({
  component: InterviewRoomEntry,
});
