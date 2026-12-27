import { Link, type LinkProps } from "@tanstack/react-router";

import type { LucideIcon } from "lucide-react";
import {
  Briefcase,
  ChevronRight,
  CircleCheck,
  ClipboardList,
  FileSignature,
  LockKeyhole,
  TimerOff,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/privacy/portal-format";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";

import { type AttentionKey, useAttention } from "./use-overview";

const ROWS: Record<AttentionKey, { icon: LucideIcon; link: LinkProps; tone: string }> = {
  privacyOverdue: {
    icon: TimerOff,
    link: { to: "/settings/privacy" },
    tone: "bg-warning-subtle text-warning",
  },
  scorecards: { icon: ClipboardList, link: { to: "/interviews" }, tone: "bg-ember-subtle text-ember-foreground" },
  offers: {
    icon: FileSignature,
    link: { to: "/offers", search: { view: "approvals" } },
    tone: "bg-ember-subtle text-ember-foreground",
  },
  jobs: {
    icon: Briefcase,
    link: { to: "/jobs", search: { status: "pending_approval" } },
    tone: "bg-ember-subtle text-ember-foreground",
  },
  privacy: { icon: LockKeyhole, link: { to: "/settings/privacy" }, tone: "bg-info-subtle text-info" },
};

/** What waits for the signed-in user, most urgent first, each a link to the place where it is done. */
export function Attention({ unit }: { unit: string }) {
  const { t, i18n } = useTranslation();
  const { items, isPending, isError, retry } = useAttention(unit);
  const number = new Intl.NumberFormat(i18n.language);

  return (
    <section
      aria-labelledby="overview-attention-title"
      data-testid="overview-attention"
      className="bg-card shadow-card flex flex-col rounded-2xl border"
    >
      <h2 id="overview-attention-title" className="px-7 pt-6 pb-3 text-2xl font-bold">
        {t("overview.attention.title")}
      </h2>
      {isPending ? (
        <div role="status" className="flex flex-col gap-2 px-6 pb-6">
          <span className="sr-only">{t("overview.attention.loading")}</span>
          <Skeleton className="h-11 w-full" />
          <Skeleton className="h-11 w-full" />
        </div>
      ) : (
        <>
          <ul className="flex flex-col px-3 pb-3">
            {items.map(({ key, count, more }) => {
              const { icon: Icon, link, tone } = ROWS[key];
              return (
                <li key={key}>
                  <Link
                    {...link}
                    data-testid={`overview-attention-${key}`}
                    className="hover:bg-muted focus-visible:ring-ring/50 flex items-center gap-4 rounded-xl px-4 py-3 text-base outline-hidden transition-colors focus-visible:ring-[3px]"
                  >
                    <span className={cn("flex size-11 shrink-0 items-center justify-center rounded-md", tone)}>
                      <Icon size={18} strokeWidth={1.75} aria-hidden="true" />
                    </span>
                    <span className="min-w-0 flex-1 font-medium">{t(`overview.attention.${key}`)}</span>
                    <span className="font-display text-2xl font-bold tabular-nums" {...USER_CONTENT}>
                      {number.format(count)}
                      {more ? "+" : ""}
                    </span>
                    <ChevronRight
                      size={16}
                      strokeWidth={1.75}
                      aria-hidden="true"
                      className="text-muted-foreground shrink-0 rtl:rotate-180"
                    />
                  </Link>
                </li>
              );
            })}
          </ul>
          {isError ? (
            <div role="alert" data-testid="overview-attention-error" className="flex flex-col gap-3 px-6 pb-6 text-sm">
              <p className="text-muted-foreground">{t("overview.attention.failed")}</p>
              <div>
                <Button type="button" variant="outline" size="sm" onClick={retry}>
                  {t("overview.retry")}
                </Button>
              </div>
            </div>
          ) : items.length === 0 ? (
            <p
              data-testid="overview-attention-none"
              className="text-muted-foreground flex items-center gap-2 px-6 pb-6 text-sm"
            >
              <CircleCheck size={18} strokeWidth={1.75} aria-hidden="true" className="shrink-0" />
              {t("overview.attention.none")}
            </p>
          ) : null}
        </>
      )}
    </section>
  );
}
