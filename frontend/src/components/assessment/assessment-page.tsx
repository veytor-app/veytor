import { useLayoutEffect, useRef, useState } from "react";

import { useNavigate } from "@tanstack/react-router";

import { flushSync } from "react-dom";
import { I18nextProvider, useTranslation } from "react-i18next";

import { AuthLayout } from "@/components/auth/auth-layout";
import { PageHeader } from "@/components/shell/page-header";
import { QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Runner, type View } from "@/lib/assessment-runner";
import { useContentLanguage } from "@/lib/content-language";
import { readLinkToken } from "@/lib/link-token";

import { Questions } from "./questions";

const credential = "veytor.assessment.token";
const position = "veytor.assessment.position";
const page = { titleKey: "assessments.runner.title" } as const;

function useRunner() {
  const navigate = useNavigate();
  const [view, setView] = useState<View>({ phase: "loading" });
  const runner = useRef<Runner>(null);
  useLayoutEffect(() => {
    let blocked = false;
    const hide = () => {
      runner.current?.close();
      runner.current = null;
      setView({ phase: "loading" });
    };
    const leave = () => flushSync(hide);
    const storageError = () => {
      blocked = true;
      runner.current?.close();
      runner.current = null;
      setView({ phase: "storage" });
    };
    const clear = () => {
      window.sessionStorage.removeItem(credential);
      window.sessionStorage.removeItem(position);
    };
    const open = () => {
      if (runner.current || document.hidden) return;
      if (blocked) {
        storageError();
        return;
      }
      try {
        const token = window.sessionStorage.getItem(credential);
        if (!token) {
          setView({ phase: "invalid" });
          return;
        }
        runner.current = new Runner(
          token,
          () => {
            if (document.hidden || window.location.hash) return false;
            try {
              if (window.sessionStorage.getItem(credential) === token) return true;
              hide();
            } catch {
              storageError();
            }
            return false;
          },
          () => {
            try {
              clear();
            } catch {
              storageError();
            }
          },
          setView,
        );
        runner.current.open();
      } catch {
        storageError();
      }
    };
    const link = (replacement: boolean) => {
      const hash = window.location.hash;
      if (hash) {
        window.history.replaceState(window.history.state, "", window.location.pathname);
        if (replacement) leave();
        else hide();
        void navigate({ to: "/assessments/open", replace: true, resetScroll: false });
        try {
          clear();
          const token = readLinkToken(hash);
          if (token && /^[A-Za-z0-9_-]+$/.test(token)) window.sessionStorage.setItem(credential, token);
          blocked = false;
        } catch {
          storageError();
          return;
        }
      }
      open();
    };
    const replace = () => link(true);
    const visibility = () => (document.hidden ? leave() : open());
    window.addEventListener("pagehide", leave);
    window.addEventListener("pageshow", open);
    window.addEventListener("hashchange", replace);
    document.addEventListener("visibilitychange", visibility);
    link(false);
    return () => {
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("pageshow", open);
      window.removeEventListener("hashchange", replace);
      document.removeEventListener("visibilitychange", visibility);
      runner.current?.close();
      runner.current = null;
    };
  }, [navigate]);
  return { view, runner: runner.current };
}

export function AssessmentPage() {
  const { view, runner } = useRunner();
  const language = useContentLanguage(view.state?.locale);
  const content = (
    <AuthLayout page={page} standalone localeSwitcher={!language}>
      <section className="w-full max-w-xl min-w-0 wrap-anywhere" data-testid="assessment-runner">
        <Content view={view} runner={runner} />
      </section>
    </AuthLayout>
  );
  return language ? <I18nextProvider i18n={language}>{content}</I18nextProvider> : content;
}

function Content({ view, runner }: { view: View; runner: Runner | null }) {
  const { t } = useTranslation();
  const { state, phase } = view;
  if (!state || !runner) {
    return (
      <div role="status" data-testid={`assessment-${phase}`}>
        <PageHeader
          compact
          title={t(`assessments.runner.${phase === "started" || phase === "invited" ? "loading" : phase}`)}
        />
        {phase === "loading" && !view.unavailable ? (
          <QueryLoading testId="assessment-loading-skeleton" label={t("assessments.runner.loading")} />
        ) : null}
        {phase === "invalid" ? <p>{t("assessments.runner.contact")}</p> : null}
        {view.unavailable ? <p>{t("assessments.runner.reconnecting")}</p> : null}
      </div>
    );
  }
  const { assessment } = state;
  const seconds = view.seconds ?? 0;
  const time = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
  return (
    <>
      <PageHeader
        compact
        title={assessment.title}
        meta={
          phase === "invited" ? (
            <>
              <span>
                {state.organization_name} · {state.job_title}
              </span>
              <Badge variant="secondary">
                {assessment.time_limit_minutes === null
                  ? t("assessments.runner.untimed")
                  : t("assessments.runner.minutes", { count: assessment.time_limit_minutes })}
              </Badge>
            </>
          ) : undefined
        }
        actions={
          phase === "started" ? (
            <div className="flex items-center gap-2">
              <Badge
                variant="secondary"
                className={seconds <= 60 ? "bg-ember-subtle text-ember-foreground" : undefined}
              >
                <span role="timer" className="tabular-nums" data-testid="assessment-time">
                  {time}
                </span>
              </Badge>
              {seconds <= 60 ? <span className="text-ember-foreground">{t("assessments.runner.warning")}</span> : null}
              <span className="sr-only" aria-live="polite" data-testid="assessment-announcement">
                {view.announcement ? t("assessments.runner.remaining", { count: view.announcement / 60 }) : null}
              </span>
            </div>
          ) : undefined
        }
      />
      {view.unavailable ? (
        <p role="alert" className="mb-4">
          {t("assessments.runner.reconnecting")}
        </p>
      ) : null}
      <div className="bg-card shadow-card rounded-xl border p-5 sm:p-6">
        {phase === "invited" ? (
          <div className="space-y-5">
            <p className="whitespace-pre-line">{assessment.instructions}</p>
            {view.noticeChanged ? <p role="alert">{t("assessments.runner.changed")}</p> : null}
            <p className="text-muted-foreground whitespace-pre-line" data-testid="assessment-notice">
              {state.notice.text}
            </p>
            <Button
              data-testid="assessment-start"
              disabled={view.starting || view.unavailable}
              onClick={() => runner.start()}
            >
              {t("assessments.runner.start")}
            </Button>
          </div>
        ) : (
          <Questions state={state} view={view} runner={runner} position={position} />
        )}
      </div>
    </>
  );
}
