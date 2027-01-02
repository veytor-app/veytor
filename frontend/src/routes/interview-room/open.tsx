import { createFileRoute } from "@tanstack/react-router";

import { InterviewRoomEntry } from "@/components/interview-room/entry";
import { LiveAttempt } from "@/components/interview-room/live";

export const Route = createFileRoute("/interview-room/open")({
  component: InterviewRoom,
});

function InterviewRoom() {
  return <InterviewRoomEntry attempt={(slot) => <LiveAttempt slot={slot} />} />;
}
