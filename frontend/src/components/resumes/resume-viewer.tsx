import { type RefObject, useCallback, useEffect, useRef } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { TriangleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { DocumentDownload, DocumentName } from "@/components/candidates/candidate-documents";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { ConsentStatusBadge } from "@/components/privacy/consent-status-badge";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { candidateDocumentsQueryOptions } from "@/lib/fast-apply";
import {
  keepsContent,
  pollPending,
  type ResumeParse,
  type ResumeWarning,
  resumeImageQuery,
  resumeParseQuery,
} from "@/lib/resume-matching";

/** A cited span of the source text, in UTF-16 code units (spec §4). */
export type CitationSpan = { page: number; start: number; end: number };

export function ResumeViewer({
  unit,
  candidateId,
  parseId,
  citation,
  returnFocus,
  open,
  onOpenChange,
}: {
  unit: string;
  candidateId: string;
  parseId: string;
  /** The span to scroll to, highlight and focus. */
  citation?: CitationSpan;
  /** What gets the focus back when the viewer closes. */
  returnFocus?: RefObject<HTMLElement | null>;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent
        closeLabel={t("candidates.resume.viewer.close")}
        closeTestId="resume-viewer-close"
        className="w-full overflow-y-auto sm:max-w-4xl"
        data-testid="resume-viewer"
        // A parse that is already cached mounts its mark before this sheet takes the focus over
        // from the drawer under it, which would take the focus back.
        onOpenAutoFocus={(event) => {
          const mark = (event.currentTarget as HTMLElement).querySelector<HTMLElement>("[data-citation]");
          if (!mark) return;
          event.preventDefault();
          mark.focus({ preventScroll: true });
        }}
        onCloseAutoFocus={(event) => {
          if (!returnFocus?.current) return;
          event.preventDefault();
          returnFocus.current.focus();
        }}
      >
        <SheetHeader>
          <SheetTitle className="font-display">{t("candidates.resume.viewer.title")}</SheetTitle>
          <SheetDescription>{t("candidates.resume.viewer.description")}</SheetDescription>
        </SheetHeader>
        {open ? <ViewerBody unit={unit} candidateId={candidateId} parseId={parseId} citation={citation} /> : null}
      </SheetContent>
    </Sheet>
  );
}

function ViewerBody({
  unit,
  candidateId,
  parseId,
  citation,
}: {
  unit: string;
  candidateId: string;
  parseId: string;
  citation: CitationSpan | undefined;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const parse = useQuery(resumeParseQuery(unit, candidateId, parseId));
  const pending = parse.data?.status === "pending";
  useEffect(() => {
    if (pending) return pollPending(client, resumeParseQuery(unit, candidateId, parseId).queryKey);
  }, [client, unit, candidateId, parseId, pending]);
  if (parse.isPending) {
    return (
      <div className="px-6">
        <QueryLoading testId="resume-viewer-loading" label={t("candidates.resume.loading")} />
      </div>
    );
  }
  if (!parse.data || (parse.isError && !keepsContent(parse))) {
    return (
      <div className="px-6">
        <QueryError
          error={parse.error}
          testId="resume-viewer-error"
          message={t("candidates.resume.loadFailed")}
          retryLabel={t("candidates.resume.retry")}
          onRetry={() => void parse.refetch()}
        />
      </div>
    );
  }
  return <ParseContent unit={unit} candidateId={candidateId} parse={parse.data} citation={citation} />;
}

const spanOf = ({ start, end }: ResumeWarning) =>
  start !== null && end !== null && end > start ? { start, end } : null;

function ParseContent({
  unit,
  candidateId,
  parse,
  citation,
}: {
  unit: string;
  candidateId: string;
  parse: ResumeParse;
  citation: CitationSpan | undefined;
}) {
  const { t } = useTranslation();
  const targets = useRef(new Map<string, HTMLElement>());
  const register = (key: string) => (element: HTMLElement | null) => {
    if (element) targets.current.set(key, element);
    else targets.current.delete(key);
  };
  const scrollTo = (index: number, warning: ResumeWarning) => {
    const target = targets.current.get(`span-${index}`) ?? targets.current.get(`page-${warning.page}`);
    target?.scrollIntoView({ block: "center" });
    target?.focus({ preventScroll: true });
  };
  const { warnings, hidden_text_removed } = parse.authenticity;
  const showCitation = useCallback((behavior: ScrollBehavior) => {
    targets.current.get("citation")?.scrollIntoView({ block: "center", behavior });
  }, []);
  useEffect(() => {
    if (!citation) return;
    targets.current.get("citation")?.focus({ preventScroll: true });
    showCitation(window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "instant" : "smooth");
  }, [citation, showCitation]);

  return (
    <div className="flex flex-col gap-4 px-6 pb-4">
      {warnings.length > 0 ? (
        <section
          aria-labelledby="resume-warnings-title"
          data-testid="resume-viewer-warnings"
          className="bg-warning-subtle flex flex-col gap-3 rounded-md border p-4"
        >
          <h3 id="resume-warnings-title" className="font-display flex items-center gap-2 text-base font-semibold">
            <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-warning" />
            {t("candidates.resume.warnings.title")}
          </h3>
          {/* Integrity signals never reject on their own. */}
          <p className="text-sm">{t("candidates.resume.warnings.review")}</p>
          <ul className="flex flex-col gap-3">
            {warnings.map((warning, index) => (
              <li
                // biome-ignore lint/suspicious/noArrayIndexKey: warnings have no ID and never reorder.
                key={`${warning.code}-${index}`}
                className="flex flex-col gap-2 text-sm"
                data-testid={`resume-viewer-warning-${index}`}
                data-code={warning.code}
              >
                <Button
                  variant="link"
                  className="text-foreground h-auto justify-start p-0 text-left whitespace-normal underline"
                  onClick={() => scrollTo(index, warning)}
                  data-testid={`resume-viewer-warning-go-${index}`}
                >
                  {t(`candidates.resume.warnings.codes.${warning.code}`)} ·{" "}
                  {t("candidates.resume.viewer.page", { page: warning.page })}
                </Button>
                {warning.limits.length > 0 ? (
                  <ul className="list-disc ps-5" data-testid={`resume-viewer-limits-${index}`}>
                    {warning.limits.map((limit) => (
                      <li key={limit}>{t(`candidates.resume.warnings.limits.${limit}`)}</li>
                    ))}
                  </ul>
                ) : null}
                {warning.excerpt !== null ? (
                  <figure className="bg-card shadow-card rounded-xl border p-3">
                    <figcaption className="text-muted-foreground text-xs">
                      {t(
                        warning.code === "hidden_text"
                          ? "candidates.resume.warnings.hiddenRemoved"
                          : "candidates.resume.warnings.excerpt",
                      )}
                    </figcaption>
                    <blockquote
                      className="border-s ps-3 font-mono text-xs break-words whitespace-pre-wrap"
                      data-testid={`resume-viewer-excerpt-${index}`}
                      {...USER_CONTENT}
                    >
                      {warning.excerpt}
                    </blockquote>
                  </figure>
                ) : null}
              </li>
            ))}
          </ul>
          {hidden_text_removed > 0 ? (
            <p className="text-sm" data-testid="resume-viewer-hidden-count">
              {t("candidates.resume.warnings.removedCount", { count: hidden_text_removed })}
            </p>
          ) : null}
        </section>
      ) : null}
      <div className="grid gap-4 md:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <div className="flex min-w-0 flex-col gap-3">
          <ResumeFile
            unit={unit}
            candidateId={candidateId}
            parse={parse}
            // A photo loads above the text and pushes the cited span away.
            onImageLoad={citation ? () => showCitation("instant") : undefined}
          />
          <SourceText parse={parse} register={register} citation={citation} />
        </div>
        <Profile parse={parse} />
      </div>
    </div>
  );
}

/** The stored file: its download, and a photo's image. Both only when the API would allow them. */
function ResumeFile({
  unit,
  candidateId,
  parse,
  onImageLoad,
}: {
  unit: string;
  candidateId: string;
  parse: ResumeParse;
  onImageLoad: (() => void) | undefined;
}) {
  const { t } = useTranslation();
  const documents = useQuery(candidateDocumentsQueryOptions(unit, candidateId));
  if (documents.isError && !keepsContent(documents)) {
    return (
      <QueryError
        error={documents.error}
        testId="resume-viewer-file-error"
        message={t("jobs.fastApply.documents.loadFailed")}
        retryLabel={t("candidates.resume.retry")}
        onRetry={() => void documents.refetch()}
      />
    );
  }
  const file = documents.data?.items.find(({ id }) => id === parse.document_id);
  if (!file?.can_download) return null;
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-2 text-sm" data-testid="resume-viewer-file">
        <DocumentName name={file.file_name} />
        <DocumentDownload unit={unit} candidate={candidateId} document={file.id} />
      </div>
      {parse.extractor === "vision_ocr" ? (
        <ResumeImage unit={unit} candidateId={candidateId} documentId={parse.document_id} onLoad={onImageLoad} />
      ) : null}
    </>
  );
}

function ResumeImage({
  unit,
  candidateId,
  documentId,
  onLoad,
}: {
  unit: string;
  candidateId: string;
  documentId: string;
  onLoad: (() => void) | undefined;
}) {
  const { t } = useTranslation();
  const image = useQuery(resumeImageQuery(unit, candidateId, documentId));
  if (image.isPending)
    return <QueryLoading testId="resume-viewer-image-loading" label={t("candidates.resume.loading")} />;
  if (image.isError) {
    return (
      <QueryError
        error={image.error}
        testId="resume-viewer-image-error"
        message={t("candidates.resume.viewer.imageFailed")}
        retryLabel={t("candidates.resume.retry")}
        onRetry={() => void image.refetch()}
      />
    );
  }
  return (
    <img
      src={image.data.url}
      alt={t("candidates.resume.viewer.imageAlt")}
      className="w-full rounded-md border"
      data-testid="resume-viewer-image"
      onLoad={onLoad}
    />
  );
}

/** The extracted text, as text only, page by page; each warning's span and the cited one are marked. */
function SourceText({
  parse,
  register,
  citation,
}: {
  parse: ResumeParse;
  register: (key: string) => (element: HTMLElement | null) => void;
  citation: CitationSpan | undefined;
}) {
  const { t } = useTranslation();
  const text = parse.source_text;
  if (text === null) {
    return (
      <p
        className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
        data-testid="resume-viewer-no-text"
      >
        {t(parse.masked_fields.length > 0 ? "candidates.resume.viewer.masked" : "candidates.resume.viewer.noText")}
      </p>
    );
  }
  const warned = parse.authenticity.warnings
    .map((warning, index) => ({ span: spanOf(warning), index }))
    .flatMap(({ span, index }) => (span ? [{ ...span, index }] : []))
    // Of two spans with one start, the longer comes first and holds the other.
    .sort((left, right) => left.start - right.start || right.end - left.end);
  // Offsets are UTF-16 code units, which `slice` counts. A span inside an earlier one is a mark
  // inside its mark, so every warning has its own target.
  const marked = (first: number, last: number, spans = warned, segment = first): React.ReactNode => {
    let at = first;
    const parts = spans.map((span, order) => {
      const from = Math.max(at, span.start);
      const to = Math.min(span.end, last);
      if (to <= from) return null;
      const before = text.slice(at, from);
      at = to;
      // A span that the citation cuts in two is one target: its first piece.
      const head = span.start >= segment;
      const inner = spans.slice(order + 1).filter((other) => Math.min(other.end, last) <= to);
      return (
        <span key={span.index}>
          {before}
          <mark
            ref={head ? register(`span-${span.index}`) : undefined}
            tabIndex={-1}
            className="bg-warning-subtle text-foreground"
            data-testid={head ? `resume-viewer-span-${span.index}` : undefined}
          >
            {marked(from, to, inner, segment)}
          </mark>
        </span>
      );
    });
    return (
      <>
        {parts}
        {text.slice(at, last)}
      </>
    );
  };

  return parse.pages.map((page) => {
    const from = Math.max(page.start, citation?.start ?? page.end);
    const to = Math.min(page.end, citation?.end ?? page.end);
    return (
      <section
        key={page.page}
        ref={register(`page-${page.page}`)}
        tabIndex={-1}
        aria-label={t("candidates.resume.viewer.page", { page: page.page })}
        className="bg-card shadow-card rounded-xl border p-5"
        data-testid={`resume-viewer-page-${page.page}`}
      >
        <p className="text-muted-foreground mb-2 font-mono text-xs">
          {t("candidates.resume.viewer.page", { page: page.page })}
        </p>
        <p className="text-sm break-words whitespace-pre-wrap" {...USER_CONTENT}>
          {to > from ? (
            <>
              {marked(page.start, from)}
              <mark
                ref={from === citation?.start ? register("citation") : undefined}
                tabIndex={-1}
                className="bg-info-subtle text-foreground border-info focus-visible:ring-ring rounded-sm border-b-2 outline-none focus-visible:ring-2"
                data-citation=""
                data-testid="resume-viewer-citation"
              >
                {marked(from, to)}
              </mark>
              {marked(to, page.end)}
            </>
          ) : (
            marked(page.start, page.end)
          )}
        </p>
      </section>
    );
  });
}

function useMonth() {
  const { i18n, t } = useTranslation();
  const format = new Intl.DateTimeFormat(i18n.language, { month: "short", year: "numeric", timeZone: "UTC" });
  return ({ start, end }: { start: string; end: string | null }) => {
    const month = (value: string) => format.format(new Date(`${value}-01T00:00:00Z`));
    return `${month(start)} – ${end === null ? t("candidates.resume.profile.present") : month(end)}`;
  };
}

function Profile({ parse }: { parse: ResumeParse }) {
  const { t } = useTranslation();
  const months = useMonth();
  const profile = parse.profile;
  if (!profile) {
    // The text shows either way; the profile is AI-derived and needs the consent (spec §4).
    const reason =
      parse.masked_fields.length > 0
        ? "masked"
        : parse.status === "succeeded" || parse.status === "awaiting_consent"
          ? "noConsent"
          : "noProfile";
    return (
      <aside
        className="bg-card self-start shadow-card rounded-xl border p-5 text-sm"
        data-testid="resume-viewer-no-profile"
        data-reason={reason}
      >
        <h3 className="font-display font-semibold">{t(`candidates.resume.profile.${reason}.title`)}</h3>
        <p className="text-muted-foreground">{t(`candidates.resume.profile.${reason}.description`)}</p>
      </aside>
    );
  }
  const place = [profile.location.city, profile.location.postal_code, profile.location.country_code]
    .filter(Boolean)
    .join(", ");
  return (
    <aside
      className="bg-card flex flex-col gap-4 self-start shadow-card rounded-xl border p-5"
      data-testid="resume-viewer-profile"
    >
      <h3 className="font-display text-base font-semibold">{t("candidates.resume.profile.title")}</h3>
      <span className="text-muted-foreground flex items-center gap-1 text-xs">
        {t("candidates.resume.profile.consent")}
        <ConsentStatusBadge status="active" testId="resume-viewer-consent" />
      </span>
      {place ? (
        <p className="text-sm" {...USER_CONTENT}>
          {place}
        </p>
      ) : null}
      <ProfileList title={t("candidates.resume.profile.positions")}>
        {profile.positions.map((position, index) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: model output can repeat an entry, and the list never reorders.
          <li key={index} className="text-sm">
            <span className="block font-medium" {...USER_CONTENT}>
              {position.title}
            </span>
            {position.employer ? (
              <span className="block" {...USER_CONTENT}>
                {position.employer}
              </span>
            ) : null}
            <span className="text-muted-foreground text-xs tabular-nums">{months(position)}</span>
          </li>
        ))}
      </ProfileList>
      <ProfileList title={t("candidates.resume.profile.skills")}>
        {profile.skills.map((skill, index) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: model output can repeat an entry, and the list never reorders.
          <li key={index} className="text-sm">
            <span className="block font-medium" {...USER_CONTENT}>
              {skill.name}
            </span>
            {skill.windows.map((entry, at) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: model output can repeat an entry, and the list never reorders.
              <span key={at} className="text-muted-foreground block text-xs tabular-nums">
                {months(entry)}
              </span>
            ))}
          </li>
        ))}
      </ProfileList>
      {profile.languages.length > 0 ? (
        <ProfileList title={t("candidates.resume.profile.languages")}>
          {profile.languages.map((language, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: model output can repeat an entry, and the list never reorders.
            <li key={index} className="text-sm" {...USER_CONTENT}>
              {[language.language, language.level].filter(Boolean).join(" · ")}
            </li>
          ))}
        </ProfileList>
      ) : null}
    </aside>
  );
}

function ProfileList({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-2">
      <h4 className="text-muted-foreground text-xs">{title}</h4>
      <ul className="flex flex-col gap-2">{children}</ul>
    </div>
  );
}
