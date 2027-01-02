import { type ReactNode, useEffect, useId, useMemo, useState } from "react";

import { useMutation, useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { I18nextProvider, useTranslation } from "react-i18next";

import { AuthLayout } from "@/components/auth/auth-layout";
import { ConsentStatusBadge } from "@/components/privacy/consent-status-badge";
import { NoticeText } from "@/components/privacy/notice-text";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { type ApiClient, isApiError } from "@/lib/api-client";
import { useContentLanguage } from "@/lib/content-language";
import { createAttemptScope, type InterviewRoom, interviewRoomApi } from "@/lib/interview-room";
import { readLinkToken } from "@/lib/link-token";

export type AttemptSlot = Omit<ReturnType<typeof createAttemptScope>, "stop"> & {
  room: InterviewRoom;
  request: <T>(
    operation: (client: ApiClient, options: { headers: HeadersInit; signal: AbortSignal }) => Promise<T>,
  ) => Promise<T>;
  refresh: () => void;
};

export function InterviewRoomEntry({ attempt }: { attempt?: (slot: AttemptSlot) => ReactNode }) {
  const navigate = useNavigate();
  const [token, setToken] = useState<string | null>();
  useEffect(() => {
    const hash = window.location.hash;
    if (hash) {
      window.history.replaceState(window.history.state, "", window.location.pathname);
      void navigate({ to: "/interview-room/open", replace: true, resetScroll: false });
      const value = readLinkToken(hash);
      setToken(value && /^[A-Za-z0-9_-]+$/.test(value) ? value : null);
    } else {
      setToken((current) => current ?? null);
    }
    // A second invitation in the same tab needs a new room, query and capture scope.
    const replace = () => {
      if (window.location.hash) window.location.reload();
    };
    window.addEventListener("hashchange", replace);
    return () => window.removeEventListener("hashchange", replace);
  }, [navigate]);
  const id = useId();
  const api = useMemo(() => interviewRoomApi(token ?? ""), [token]);
  const query = useQuery({
    queryKey: ["interview-room", id],
    queryFn: ({ signal }) => api.load(signal),
    enabled: Boolean(token),
    gcTime: 0,
    retry: false,
    networkMode: "always",
    staleTime: Infinity,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  const language = useContentLanguage(query.data?.locale);
  const { t } = useTranslation();
  const [decision, setDecision] = useState<"changed" | InterviewRoom["notices"]["interview_recording"]>();
  const [optedOut, setOptedOut] = useState(false);
  // A restart the room asked for replaces it, for a new scope and no stale error. Any other refetch,
  // failed or not, leaves a loaded room and its attempt alone.
  const [restart, setRestart] = useState<"pending" | "failed">();
  const refresh = () => {
    setRestart("pending");
    void query.refetch().then((result) => setRestart(result.isError ? "failed" : undefined));
  };
  const refused = isApiError(query.error) && (query.error.status === 401 || query.error.status === 403);

  let content: ReactNode;
  if (token === null || (isApiError(query.error) && query.error.status === 401)) {
    content = <p data-testid="interview-room-invalid">{t("interviewRoom.invalid")}</p>;
  } else if (query.isError && (restart === "failed" || refused || !query.data)) {
    content =
      isApiError(query.error) && query.error.status === 403 ? (
        <p data-testid="interview-room-unavailable">{t("interviewRoom.unavailable")}</p>
      ) : (
        <QueryError
          error={query.error}
          testId="interview-room-error"
          message={t("interviewRoom.failed")}
          retryLabel={t("interviewRoom.retry")}
          onRetry={refresh}
        />
      );
  } else if (restart === "pending" || !query.data) {
    content = <QueryLoading testId="interview-room-loading" label={t("interviewRoom.loading")} />;
  } else {
    const room = query.data;
    const notice = room.notices.interview_recording;
    const changed =
      decision === "changed" ||
      (decision !== undefined && (decision.version !== notice.version || decision.sha256 !== notice.sha256));
    content = (
      <Room
        room={room}
        api={api}
        attempt={attempt}
        changed={changed}
        optedOut={optedOut}
        onOptOut={() => setOptedOut(true)}
        refresh={(next) => {
          if (next) setDecision(next);
          refresh();
        }}
      />
    );
  }
  const page = (
    <AuthLayout standalone localeSwitcher={!language} page={{ titleKey: "interviewRoom.title" }}>
      <div className="w-full max-w-5xl" data-testid="interview-room">
        {content}
      </div>
    </AuthLayout>
  );
  return language ? <I18nextProvider i18n={language}>{page}</I18nextProvider> : page;
}

function Room({
  room,
  api,
  attempt,
  changed,
  optedOut,
  onOptOut,
  refresh,
}: {
  room: InterviewRoom;
  api: ReturnType<typeof interviewRoomApi>;
  attempt?: (slot: AttemptSlot) => ReactNode;
  changed: boolean;
  optedOut: boolean;
  onOptOut: () => void;
  refresh: (decision?: "changed" | InterviewRoom["notices"]["interview_recording"]) => void;
}) {
  const { t } = useTranslation();
  const [scope, setScope] = useState<ReturnType<typeof createAttemptScope>>();
  // The attempt ends the interview itself, and its recording is still uploading by then.
  const [status] = useState(room.status);
  useEffect(() => {
    const current = createAttemptScope();
    setScope(current);
    return current.stop;
  }, []);

  const choice = useMutation({
    mutationFn: async (action: "consent" | "optOut") => {
      if (action === "optOut") {
        scope?.stop();
        const result = await api.optOut();
        if (result?.status !== "opted_out") throw new Error("Invalid opt-out response");
      } else {
        await api.consent(room.notices.interview_recording, scope?.signal);
      }
    },
    onSuccess: (_, action) => {
      if (action === "optOut") onOptOut();
      else if (!scope?.signal.aborted) refresh(room.notices.interview_recording);
    },
    onError: (error) => {
      if (isApiError(error) && error.status === 409) {
        refresh(error.type === "urn:talvoro:problem:notice-changed" ? "changed" : undefined);
      }
    },
  });

  if (optedOut || room.status === "opted_out") {
    return (
      <p role="status" data-testid="interview-room-opted-out">
        {t("interviewRoom.optedOut")}
      </p>
    );
  }
  if (status !== "invited" && status !== "in_progress") {
    return (
      <p role="status" data-testid="interview-room-ended">
        {t("interviewRoom.ended")}
      </p>
    );
  }
  if (isApiError(choice.error) && choice.error.status === 401) {
    return <p data-testid="interview-room-invalid">{t("interviewRoom.invalid")}</p>;
  }
  // A candidate never sees the staff "Access denied" page.
  if (isApiError(choice.error) && choice.error.status === 403) {
    return <p data-testid="interview-room-unavailable">{t("interviewRoom.unavailable")}</p>;
  }
  if (!scope) return <QueryLoading testId="interview-room-loading" label={t("interviewRoom.loading")} />;
  const { signal, accept, registerCleanup } = scope;
  const active = room.consent === "active" && !changed;
  return (
    <>
      <PageHeader
        compact
        meta={<ConsentStatusBadge status={active ? "active" : "none"} testId="interview-room-consent-status" />}
        title={<span data-user-content="">{room.job_title}</span>}
        description={t("interviewRoom.organization", { organization: room.organization_name })}
        actions={<HumanChoice disabled={choice.isPending} confirm={() => choice.mutate("optOut")} />}
      />
      {choice.isPending ? (
        <QueryLoading testId="interview-room-saving" label={t("interviewRoom.loading")} />
      ) : choice.isError ? (
        <QueryError
          error={choice.error}
          testId="interview-room-choice-error"
          message={t("interviewRoom.uncertain")}
          retryLabel={t("interviewRoom.refresh")}
          onRetry={() => refresh()}
        />
      ) : (
        <div className="flex flex-col gap-4">
          {active && (
            // The attempt screens draw their own cards.
            <section
              className={attempt ? undefined : "bg-card shadow-card rounded-xl border p-5"}
              data-testid="interview-room-attempt"
            >
              {!attempt && <p role="status">{t("interviewRoom.active")}</p>}
              {attempt?.({
                room,
                signal,
                request: (operation) => api.request(signal, operation),
                refresh: () => {
                  if (!signal.aborted) refresh();
                },
                registerCleanup,
                accept,
              })}
            </section>
          )}
          {changed && (
            <p role="alert" data-testid="interview-room-changed">
              {t("interviewRoom.changed")}
            </p>
          )}
          <div className="grid gap-4 md:grid-cols-3">
            {(["ai_disclosure", "privacy", "interview_recording"] as const).map((key) => (
              <NoticeText
                key={key}
                testId={`interview-room-${key}`}
                lang={room.locale}
                label={t(
                  key === "ai_disclosure"
                    ? "interviewRoom.ai"
                    : key === "privacy"
                      ? "interviewRoom.privacy"
                      : "interviewRoom.recording",
                )}
                text={room.notices[key].text}
                className="min-w-0 break-words md:max-h-80 md:overflow-y-auto"
              />
            ))}
          </div>
          {!active && (
            <Button
              className="self-start"
              data-testid="interview-room-consent"
              onClick={() => choice.mutate("consent")}
            >
              {t("interviewRoom.consent")}
            </Button>
          )}
        </div>
      )}
    </>
  );
}

function HumanChoice({ disabled, confirm }: { disabled: boolean; confirm: () => void }) {
  const { t } = useTranslation();
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button variant="outline" disabled={disabled} data-testid="interview-room-human">
          {t("interviewRoom.human")}
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("interviewRoom.confirm")}</AlertDialogTitle>
          <AlertDialogDescription>{t("interviewRoom.explanation")}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel data-testid="interview-room-back">{t("interviewRoom.back")}</AlertDialogCancel>
          <AlertDialogAction data-testid="interview-room-confirm" onClick={confirm}>
            {t("interviewRoom.request")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
