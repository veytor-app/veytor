import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { Monitor, Smartphone } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  LeaveDialog,
  type UnitSwitch,
  type UnsavedInUnit,
  useLeaveGuard,
  useReportUnsaved,
} from "@/components/shell/leave-guard";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";
import { businessUnitQueryOptions } from "@/lib/business-units";
import { withPlaceholders } from "@/lib/career-blocks";
import { resolvePalette } from "@/lib/career-palette";
import {
  type CareerDocument,
  type CareerLanguage,
  type CareerRevision,
  type CareerSettings,
  type CareerVertical,
  careerHistory,
  careerKey,
  careerRevision,
  careerSettings,
  generateCareer,
  isCareerWriteOutcomeUnknown,
  publishCareer,
  saveCareer,
  saveCareerSlug,
} from "@/lib/career-site";
import { jobsQueryOptions } from "@/lib/jobs/api";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { bindToIdentity, getIdentityEpoch } from "@/lib/session";

import { DocumentEditor } from "./editor";
import { GenerateError } from "./generate-error";
import { InspirationGallery } from "./inspiration-gallery";
import { RolesBoard, SiteRenderer } from "./site-renderer";
import { useTemplateTexts } from "./use-template-texts";

type Target = { id: string; expected: string | null };
type ActionInput =
  | { kind: "generate"; prompt: string; language: CareerLanguage; parent: string | null }
  | { kind: "save"; document: CareerDocument; language: CareerLanguage; parent: string | null }
  | { kind: "publish"; target: Target; slug?: string };

type Action = ActionInput & { epoch: number };

type BuilderProps = {
  unitId: string;
  onUnsavedChange: (unsaved: UnsavedInUnit | null) => void;
  /** Set while the edits of this unit hold back a switch to another one. */
  unitSwitch: UnitSwitch | null;
};

export function CareerSiteBuilder({ unitId, onUnsavedChange, unitSwitch }: BuilderProps) {
  const { t } = useTranslation();
  const me = useMe();
  const settings = useQuery(careerSettings(unitId));
  const unit = useQuery(businessUnitQueryOptions(unitId));
  if (settings.isPending || unit.isPending)
    return <QueryLoading testId="career-site-loading" label={t("jobs.careerSite.loading")} />;
  // A failed background refetch keeps the cached data and whatever is being edited. A 403 means the
  // permission is gone, so it still replaces the builder.
  const error = settings.error ?? unit.error;
  if (!settings.data || !unit.data || (isApiError(error) && error.status === 403))
    return (
      <QueryError
        error={error}
        message={t("jobs.careerSite.failed")}
        retryLabel={t("jobs.retry")}
        onRetry={() => {
          void settings.refetch();
          void unit.refetch();
        }}
        testId="career-site-error"
      />
    );
  return (
    <Builder
      unitId={unitId}
      onUnsavedChange={onUnsavedChange}
      unitSwitch={unitSwitch}
      vertical={unit.data.industry_vertical ?? null}
      name={unit.data.branding_config.display_name ?? me?.organization.name ?? unit.data.name}
      organizationSlug={me?.organization.slug ?? ""}
      settings={settings.data}
    />
  );
}

function Builder({
  unitId,
  name,
  vertical,
  organizationSlug,
  settings,
  onUnsavedChange,
  unitSwitch,
}: BuilderProps & {
  name: string;
  vertical: CareerVertical | null;
  organizationSlug: string;
  settings: CareerSettings;
}) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const [prompt, setPrompt] = useState("");
  const [chosenLanguage, setLanguage] = useState<CareerLanguage>();
  const [mobile, setMobile] = useState(false);
  const [target, setTarget] = useState<Target | null>(null);
  const [slug, setSlug] = useState(settings.career_site_slug ?? "");
  const [conflict, setConflict] = useState<"published" | "slugFixed" | "needsSlug" | null>(null);
  const [notice, setNotice] = useState(false);
  const [exploring, setExploring] = useState(false);
  // The unsaved edits and the revision they started from, which outlives a newer revision made elsewhere.
  const [draft, setDraft] = useState<{ revision: CareerRevision; document: CareerDocument } | null>(null);
  const unsaved = draft !== null;
  // Leaving would drop them.
  const { blocker: leaving, openedBy } = useLeaveGuard(unsaved);
  useReportUnsaved(unsaved, unitId, openedBy, onUnsavedChange);
  // Both questions share one dialog: leaving the page, and switching the business unit.
  const stay = () => {
    leaving.reset?.();
    unitSwitch?.stay();
  };
  const revision = useQuery({
    ...careerRevision(unitId, settings.latest_revision_id ?? ""),
    enabled: !!settings.latest_revision_id,
  });
  const language = chosenLanguage ?? revision.data?.language ?? (i18n.language === "pt-BR" ? "pt-BR" : "en-US");
  const history = useQuery(careerHistory(unitId));
  const templateTexts = useTemplateTexts(unitId, target?.id);
  // One per kind: the unknown outcome of one kind of write says nothing about another that was never sent.
  const [writes] = useState(() => ({
    generate: onlineWrites(isCareerWriteOutcomeUnknown),
    save: onlineWrites(isCareerWriteOutcomeUnknown),
    publish: onlineWrites(isCareerWriteOutcomeUnknown),
  }));
  async function send(action: Action) {
    if (action.epoch !== getIdentityEpoch()) return;
    const sameIdentity = bindToIdentity();
    if (action.kind === "generate")
      return generateCareer(unitId, {
        language: action.language,
        prompt: action.prompt,
        parent_revision_id: action.parent,
      });
    if (action.kind === "save")
      return saveCareer(unitId, {
        language: action.language,
        document: action.document,
        parent_revision_id: action.parent,
      });
    if (action.slug) await saveCareerSlug(unitId, action.slug);
    return sameIdentity(() => publishCareer(unitId, action.target.id, action.target.expected));
  }
  const mutation = useMutation({
    mutationFn: (action: Action) => writes[action.kind](() => send(action)),
    onSuccess: async (_result, action) => {
      if (action.epoch !== getIdentityEpoch()) return;
      if (action.kind === "generate") setPrompt("");
      setTarget(null);
      setExploring(false);
      setNotice(true);
      await client.invalidateQueries({ queryKey: careerKey(unitId) });
      if (action.kind === "save") setDraft(null);
    },
    onError: async (error, action) => {
      if (action.epoch !== getIdentityEpoch()) return;
      const conflicted = isApiError(error) && error.type.endsWith(":career-site-conflict");
      // After a lost answer the history is read again, so a stored revision shows there.
      if (!conflicted && action.kind !== "publish" && !isCareerWriteOutcomeUnknown(error)) return;
      if (conflicted) setTarget(null);
      await client.invalidateQueries({ queryKey: careerKey(unitId) });
      if (!conflicted || action.kind !== "publish") return;
      // One problem type covers three rules, so the reloaded settings say which one was broken.
      const current = await client.fetchQuery(careerSettings(unitId));
      if (action.epoch !== getIdentityEpoch()) return;
      if (current.published_revision_id !== action.target.expected) setConflict("published");
      else setConflict(current.career_site_slug ? "slugFixed" : "needsSlug");
    },
  });
  const busy = mutation.isPending;
  // The slug is saved on its own before the publish, and only that write answers with a plain conflict.
  const slugTaken =
    mutation.variables?.kind === "publish" && isApiError(mutation.error) && mutation.error.type.endsWith(":conflict");
  const writeError = slugTaken ? t("jobs.careerSite.slugTaken") : t(failureKey(mutation.error));
  function submit(action: ActionInput) {
    setConflict(null);
    setNotice(false);
    mutation.mutate({ ...action, epoch: getIdentityEpoch() });
  }
  function confirm(id: string) {
    mutation.reset();
    setTarget({ id, expected: settings.published_revision_id });
    setSlug(settings.career_site_slug ?? "");
  }
  const published = history.data?.find((item) => item.id === settings.published_revision_id);
  const editing = draft?.revision ?? revision.data;
  const outdated = unsaved && draft.revision.id !== settings.latest_revision_id && !busy;
  function edit(from: CareerRevision, next: CareerDocument) {
    const same = JSON.stringify(next) === JSON.stringify(from.document);
    setDraft(same ? null : { revision: from, document: next });
  }
  const gallery = (
    <InspirationGallery
      unitVertical={vertical}
      language={language}
      surfaces={settings.surfaces}
      name={name}
      logoUrl={editing?.document.theme.logo_url ?? null}
      busy={busy || (!!settings.latest_revision_id && !revision.data)}
      unsaved={unsaved}
      onUse={(document) => submit({ kind: "save", document, language, parent: settings.latest_revision_id })}
    />
  );
  const address = settings.public_url ?? `${window.location.origin}/careers/${organizationSlug}/${slug}`;
  return (
    <div className="grid gap-5" data-testid="career-site-builder">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h1 className="font-display text-2xl font-semibold">{t("nav.settingsCareerSite")}</h1>
          <p className="text-muted-foreground text-sm">{t("jobs.careerSite.builderDescription")}</p>
        </div>
        <a href="#career-preview" className="text-sm underline underline-offset-4 xl:hidden">
          {t("jobs.careerSite.preview")}
        </a>
        {settings.latest_revision_id && (
          <Button variant="outline" onClick={() => setExploring(true)} data-testid="career-explore">
            {t("jobs.careerSite.gallery.explore")}
          </Button>
        )}
        <Button
          disabled={busy || unsaved || !revision.data || revision.data.id === settings.published_revision_id}
          onClick={() => revision.data && confirm(revision.data.id)}
          data-testid="career-publish"
        >
          {t("jobs.careerSite.publish")}
        </Button>
      </header>
      {settings.public_url && settings.published_revision_id && (
        <a
          className="text-foreground text-sm break-all underline"
          href={settings.public_url}
          target="_blank"
          rel="noreferrer"
          data-testid="career-public-link"
        >
          {settings.public_url}
        </a>
      )}
      {conflict ? (
        <div role="alert" className="bg-warning-subtle rounded-md border p-3 text-sm" data-testid="career-conflict">
          {t(`jobs.careerSite.conflicts.${conflict}`)}
          {conflict === "published" && published?.published_at && (
            <p className="mt-1 break-words" data-testid="career-conflict-revision">
              {t("jobs.careerSite.publishedNow", { revision: published.prompt ?? t("jobs.careerSite.manual") })}{" "}
              <span className="font-mono">{new Date(published.published_at).toLocaleString(i18n.language)}</span>
            </p>
          )}
        </div>
      ) : (
        mutation.isError &&
        (mutation.variables.kind === "generate" ? (
          <GenerateError error={mutation.error} />
        ) : (
          <p role="alert" className="text-destructive rounded-md border p-3 text-sm" data-testid="career-error">
            {writeError}
          </p>
        ))
      )}
      {notice && !busy && (
        <p role="status" className="text-foreground text-sm">
          {t("jobs.careerSite.saved")}
        </p>
      )}
      {!settings.latest_revision_id && (
        <section className="grid min-w-0 gap-3" aria-labelledby="career-gallery-title">
          <h2 id="career-gallery-title" className="font-display text-lg font-semibold">
            {t("jobs.careerSite.gallery.title")}
          </h2>
          {gallery}
        </section>
      )}
      <div className="grid min-w-0 gap-4 xl:grid-cols-[minmax(260px,1fr)_minmax(0,2fr)]">
        <div className="bg-card grid content-start gap-4 shadow-card rounded-xl border p-5">
          <h2 className="font-display text-lg font-semibold">{t("jobs.careerSite.chat")}</h2>
          <ol className="grid max-h-72 gap-3 overflow-y-auto" data-testid="career-prompt-history">
            {revision.data?.prompt_history.map((entry, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: Immutable history entries have no ID.
              <li key={`${entry.at}:${index}`} className="rounded-md border p-3 text-sm">
                <p className="text-muted-foreground font-mono text-xs">
                  {new Date(entry.at).toLocaleString(i18n.language)}
                </p>
                <p className="mt-1 break-words whitespace-pre-wrap">{entry.prompt}</p>
              </li>
            ))}
          </ol>
          <form
            className="grid gap-3"
            onSubmit={(event) => {
              event.preventDefault();
              submit({ kind: "generate", prompt: prompt.trim(), language, parent: settings.latest_revision_id });
            }}
          >
            <label className="grid gap-1 text-sm">
              {t("jobs.careerSite.language")}
              <select
                value={language}
                onChange={(event) => setLanguage(event.target.value === "pt-BR" ? "pt-BR" : "en-US")}
                className="bg-background rounded-md border p-2"
                disabled={busy}
              >
                <option value="en-US">{t("jobs.careerSite.english")}</option>
                <option value="pt-BR">{t("jobs.careerSite.portuguese")}</option>
              </select>
            </label>
            <label htmlFor="career-prompt" className="grid gap-1 text-sm">
              {t("jobs.careerSite.prompt")}
              <Textarea
                value={prompt}
                onChange={(event) => setPrompt(event.target.value)}
                maxLength={2000}
                required
                disabled={busy}
                data-testid="career-prompt"
                id="career-prompt"
              />
            </label>
            <Button disabled={busy || unsaved || !prompt.trim()} data-testid="career-generate" type="submit">
              {busy
                ? t("jobs.careerSite.working")
                : t(settings.latest_revision_id ? "jobs.careerSite.refine" : "jobs.careerSite.generate")}
            </Button>
          </form>
          {outdated && (
            <p role="status" className="bg-warning-subtle rounded-md border p-3 text-sm" data-testid="career-outdated">
              {t("jobs.careerSite.outdated")}
            </p>
          )}
          {editing && (
            <ManualEditor
              key={editing.id}
              revision={editing}
              document={draft?.document ?? editing.document}
              dirty={unsaved}
              busy={busy}
              onChange={(next) => edit(editing, next)}
              save={(document) => submit({ kind: "save", document, parent: editing.id, language: editing.language })}
            />
          )}
        </div>
        <div id="career-preview" className="bg-card min-w-0 shadow-card rounded-xl border">
          <div className="flex flex-wrap items-center justify-between gap-3 border-b p-3">
            <h2 className="font-display font-semibold">{t("jobs.careerSite.preview")}</h2>
            {unsaved && (
              <p
                role="status"
                className="bg-warning-subtle me-auto rounded-md border px-2 py-1 text-sm"
                data-testid="career-unsaved"
              >
                {t("jobs.careerSite.unsaved")}
              </p>
            )}
            <div className="flex gap-1">
              <Button
                size="sm"
                variant={mobile ? "outline" : "secondary"}
                aria-pressed={!mobile}
                onClick={() => setMobile(false)}
                data-testid="career-desktop"
              >
                <Monitor size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("jobs.careerSite.desktop")}
              </Button>
              <Button
                size="sm"
                variant={mobile ? "secondary" : "outline"}
                aria-pressed={mobile}
                onClick={() => setMobile(true)}
                data-testid="career-mobile"
              >
                <Smartphone size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("jobs.careerSite.mobile")}
              </Button>
            </div>
          </div>
          <div className="overflow-auto p-3" data-testid="career-preview">
            {editing ? (
              <div
                className={
                  mobile
                    ? "mx-auto w-[390px] overflow-hidden rounded-md border"
                    : "w-full overflow-hidden rounded-md border"
                }
                data-testid="career-preview-frame"
              >
                <Preview
                  revision={editing}
                  document={draft?.document ?? editing.document}
                  surfaces={settings.surfaces}
                  name={name}
                  unitId={unitId}
                  organizationSlug={organizationSlug}
                />
              </div>
            ) : settings.latest_revision_id ? (
              revision.isError ? (
                <QueryError
                  error={revision.error}
                  message={t("jobs.careerSite.failed")}
                  retryLabel={t("jobs.retry")}
                  onRetry={() => void revision.refetch()}
                  testId="career-revision-error"
                />
              ) : (
                <QueryLoading testId="career-revision-loading" label={t("jobs.careerSite.loading")} />
              )
            ) : (
              <p className="text-muted-foreground p-8 text-sm">{t("jobs.careerSite.emptyPreview")}</p>
            )}
          </div>
        </div>
      </div>
      <section className="bg-card grid gap-3 shadow-card rounded-xl border p-5" data-testid="career-history">
        <h2 className="font-display text-lg font-semibold">{t("jobs.careerSite.history")}</h2>
        {history.isError ? (
          <QueryError
            error={history.error}
            message={t("jobs.careerSite.failed")}
            retryLabel={t("jobs.retry")}
            onRetry={() => void history.refetch()}
            testId="career-history-error"
          />
        ) : history.isPending ? (
          <QueryLoading testId="career-history-loading" label={t("jobs.careerSite.loading")} />
        ) : (
          <ul className="divide-y">
            {history.data.map((item) => (
              <li
                key={item.id}
                className="flex flex-wrap justify-between gap-3 py-3"
                data-testid={`career-revision-${item.id}`}
              >
                <div className="min-w-0 flex-1">
                  <p className="font-medium break-words">{item.prompt ?? t("jobs.careerSite.manual")}</p>
                  <p className="text-muted-foreground font-mono text-xs">
                    {t(`jobs.careerSite.status.${item.status}`)} ·{" "}
                    {new Date(item.created_at).toLocaleString(i18n.language)}
                  </p>
                </div>
                {item.status !== "published" && (
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={busy || unsaved}
                    onClick={() => confirm(item.id)}
                    data-testid={`career-publish-${item.id}`}
                  >
                    {t(item.status === "archived" ? "jobs.careerSite.rollback" : "jobs.careerSite.publishVersion")}
                  </Button>
                )}
              </li>
            ))}
          </ul>
        )}
      </section>
      <Dialog open={exploring} onOpenChange={(open) => !busy && setExploring(open)}>
        {exploring && (
          <DialogContent className="top-1/2 max-h-[90dvh] -translate-y-1/2 overflow-auto p-5 sm:max-w-5xl">
            <DialogTitle>{t("jobs.careerSite.gallery.title")}</DialogTitle>
            <DialogDescription>{t("jobs.careerSite.gallery.description")}</DialogDescription>
            {mutation.isError && (
              <p role="alert" className="text-destructive text-sm">
                {writeError}
              </p>
            )}
            {gallery}
            <Button
              variant="outline"
              className="justify-self-end"
              disabled={busy}
              onClick={() => setExploring(false)}
              data-testid="career-explore-close"
            >
              {t("jobs.careerSite.cancel")}
            </Button>
          </DialogContent>
        )}
      </Dialog>
      <LeaveDialog
        open={leaving.status === "blocked" || !!unitSwitch}
        onStay={stay}
        onLeave={() => (leaving.status === "blocked" ? leaving.proceed?.() : unitSwitch?.leave())}
        title={t("jobs.careerSite.leave.title")}
        description={t("jobs.careerSite.leave.description")}
        stayLabel={t("jobs.careerSite.leave.stay")}
        leaveLabel={t("jobs.careerSite.leave.confirm")}
        testId="career-leave"
      />
      <Dialog
        open={!!target}
        onOpenChange={(open) => {
          if (!open && !busy) setTarget(null);
        }}
      >
        {target && (
          <DialogContent className="top-1/2 max-h-[90dvh] -translate-y-1/2 overflow-auto p-5">
            <DialogTitle>{t("jobs.careerSite.confirmPublish")}</DialogTitle>
            <DialogDescription>{t("jobs.careerSite.confirmDescription")}</DialogDescription>
            {mutation.isError && (
              <p role="alert" className="text-destructive text-sm" data-testid="career-publish-error">
                {writeError}
              </p>
            )}
            {templateTexts.status === "checked" && templateTexts.sections.length > 0 && (
              <p
                role="status"
                className="bg-warning-subtle my-3 rounded-md border p-3 text-sm"
                data-testid="career-template-texts"
              >
                {t("jobs.careerSite.templateTexts.unchanged", {
                  sections: new Intl.ListFormat(i18n.language).format(
                    templateTexts.sections.map((type) => t(`jobs.careerSite.blockTypes.${type}`)),
                  ),
                })}
              </p>
            )}
            {templateTexts.status === "failed" && (
              <p
                role="status"
                className="bg-warning-subtle my-3 rounded-md border p-3 text-sm"
                data-testid="career-template-texts-unchecked"
              >
                {t("jobs.careerSite.templateTexts.unchecked")}
              </p>
            )}
            <form
              className="grid gap-3"
              onSubmit={(event) => {
                event.preventDefault();
                submit({ kind: "publish", target, slug: !settings.career_site_slug ? slug : undefined });
              }}
            >
              {!settings.career_site_slug && (
                <label htmlFor="career-slug" className="grid gap-1 text-sm">
                  {t("jobs.careerSite.slug")}
                  <Input
                    required
                    minLength={3}
                    maxLength={63}
                    pattern={"[a-z0-9][a-z0-9\\-]{1,61}[a-z0-9]"}
                    value={slug}
                    onChange={(event) => setSlug(event.target.value)}
                    disabled={busy}
                    data-testid="career-slug"
                    id="career-slug"
                  />
                </label>
              )}
              <p className="font-mono text-sm break-all" data-testid="career-publish-address">
                {address}
              </p>
              <div className="flex justify-end gap-2">
                <Button variant="outline" type="button" disabled={busy} onClick={() => setTarget(null)}>
                  {t("jobs.careerSite.cancel")}
                </Button>
                <Button
                  disabled={busy || slug === "jobs" || templateTexts.status === "checking"}
                  type="submit"
                  data-testid="career-confirm-publish"
                >
                  {t("jobs.careerSite.publish")}
                </Button>
              </div>
            </form>
          </DialogContent>
        )}
      </Dialog>
    </div>
  );
}

function failureKey(error: unknown) {
  if (isNotSent(error)) return "errors.notSent";
  return isCareerWriteOutcomeUnknown(error) ? "jobs.careerSite.unconfirmed" : "jobs.careerSite.writeFailed";
}

/** The site as the edits would show it, before anything is saved. */
function Preview({
  revision,
  document,
  surfaces,
  name,
  unitId,
  organizationSlug,
}: {
  revision: CareerRevision;
  document: CareerDocument;
  surfaces: CareerSettings["surfaces"];
  name: string;
  unitId: string;
  organizationSlug: string;
}) {
  const { t } = useTranslation(undefined, { lng: revision.language });
  const { theme } = document;
  const stored = revision.document.theme;
  const recolored = theme.brand_primary_color !== stored.brand_primary_color || theme.theme_mode !== stored.theme_mode;
  // A half typed color keeps the stored one.
  const palette =
    (recolored && resolvePalette(theme.brand_primary_color, theme.theme_mode, surfaces[theme.theme_mode].surface)) ||
    revision.palette;
  return (
    <SiteRenderer
      blocks={withPlaceholders(document.blocks, (field) => t(`jobs.careerSite.fields.${field}`))}
      theme={{ ...theme, palette, surfaces }}
      language={revision.language}
      name={name}
      roles={(filters) => (
        <PreviewRoles
          unitId={unitId}
          organizationSlug={organizationSlug}
          filters={filters}
          language={revision.language}
        />
      )}
    />
  );
}

function ManualEditor({
  revision,
  document,
  dirty,
  busy,
  save,
  onChange,
}: {
  revision: CareerRevision;
  document: CareerDocument;
  dirty: boolean;
  busy: boolean;
  save: (document: CareerDocument) => void;
  onChange: (document: CareerDocument) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="border-t pt-3">
      <h2 className="font-display font-semibold">{t("jobs.careerSite.manual")}</h2>
      {revision.palette.adjusted && (
        <div role="status" className="grid gap-1 rounded-md border p-3 text-sm" data-testid="career-color-adjustment">
          <p>{t("jobs.careerSite.adjusted")}</p>
          <p className="font-mono">
            {t("jobs.careerSite.requested")} {revision.document.theme.brand_primary_color}
          </p>
          <p className="font-mono">
            {t("jobs.careerSite.applied")} {revision.palette.primary}
          </p>
        </div>
      )}
      <details className="mt-3">
        <summary className="cursor-pointer text-sm" data-testid="career-edit-document">
          {t("jobs.careerSite.editDocument")}
        </summary>
        <form
          className="mt-3 grid gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            save(document);
          }}
        >
          <DocumentEditor document={document} onChange={onChange} disabled={busy} />
          <Button type="submit" disabled={busy || !dirty} data-testid="career-save">
            {t("jobs.careerSite.saveRevision")}
          </Button>
          {dirty && (
            <Button
              variant="outline"
              type="button"
              disabled={busy}
              onClick={() => onChange(revision.document)}
              data-testid="career-discard"
            >
              {t("jobs.careerSite.discard")}
            </Button>
          )}
        </form>
      </details>
    </div>
  );
}

function PreviewRoles({
  unitId,
  organizationSlug,
  filters,
  language,
}: {
  unitId: string;
  organizationSlug: string;
  filters: components["schemas"]["CareerSiteRoleFilters"];
  language: CareerLanguage;
}) {
  const { t } = useTranslation();
  const query = useQuery(jobsQueryOptions(unitId, "open"));
  const [country, setCountry] = useState("");
  const [department, setDepartment] = useState("");
  const jobs = query.data?.items ?? [];
  const facets = {
    countries: [...new Set(jobs.map((job) => job.location.country_code))].sort(),
    departments: [...new Set(jobs.flatMap((job) => (job.department ? [job.department] : [])))].sort(),
  };
  return (
    <RolesBoard
      jobs={jobs.filter(
        (job) => (!country || job.location.country_code === country) && (!department || job.department === department),
      )}
      facets={facets}
      filters={filters}
      country={country}
      department={department}
      onCountry={setCountry}
      onDepartment={setDepartment}
      preview
      language={language}
      organizationSlug={organizationSlug}
    >
      {query.isError ? (
        <QueryError
          error={query.error}
          message={t("jobs.careerSite.failed")}
          retryLabel={t("jobs.retry")}
          onRetry={() => void query.refetch()}
          testId="career-preview-jobs-error"
        />
      ) : query.isPending ? (
        <QueryLoading testId="career-preview-jobs-loading" label={t("jobs.careerSite.loading")} />
      ) : undefined}
    </RolesBoard>
  );
}
