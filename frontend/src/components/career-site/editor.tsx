import { useId, useState } from "react";

import { ArrowDown, ArrowUp, Plus, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { emptyBlock, isRemovableBlock, optionalBlockTypes } from "@/lib/career-blocks";
import type { CareerBlock, CareerDocument } from "@/lib/career-site";

const fontPairs = ["veytor", "system_sans", "system_serif"] as const;

export function DocumentEditor({
  document,
  onChange,
  disabled,
}: {
  document: CareerDocument;
  onChange: (document: CareerDocument) => void;
  disabled: boolean;
}) {
  const { t } = useTranslation();
  // The section just added starts open, so that its empty texts are in view.
  const [added, setAdded] = useState<CareerBlock["type"] | null>(null);
  const missing = optionalBlockTypes.filter((type) => !document.blocks.some((block) => block.type === type));
  function add(type: (typeof optionalBlockTypes)[number]) {
    setAdded(type);
    onChange({ ...document, blocks: [...document.blocks, emptyBlock(type)] });
  }
  function remove(index: number) {
    onChange({ ...document, blocks: document.blocks.filter((_, position) => position !== index) });
  }
  function editTheme(patch: Partial<CareerDocument["theme"]>) {
    onChange({ ...document, theme: { ...document.theme, ...patch } });
  }
  function editBlock(index: number, block: CareerBlock) {
    onChange({ ...document, blocks: document.blocks.map((value, position) => (position === index ? block : value)) });
  }
  function move(index: number, offset: number) {
    const blocks = [...document.blocks];
    const other = index + offset;
    const block = blocks[index];
    const adjacent = blocks[other];
    if (!block || !adjacent) return;
    blocks[index] = adjacent;
    blocks[other] = block;
    onChange({ ...document, blocks });
  }
  return (
    <fieldset disabled={disabled} className="grid min-w-0 gap-4">
      <div className="grid gap-3">
        <h3 className="font-display font-semibold">{t("jobs.careerSite.theme")}</h3>
        <label className="grid gap-1 text-sm">
          {t("jobs.careerSite.mode")}
          <select
            className="bg-card border-input shadow-control h-11 rounded-md border px-4 text-sm"
            data-testid="career-theme-mode"
            value={document.theme.theme_mode}
            onChange={(event) => editTheme({ theme_mode: event.target.value === "dark" ? "dark" : "light" })}
          >
            <option value="light">{t("jobs.careerSite.light")}</option>
            <option value="dark">{t("jobs.careerSite.dark")}</option>
          </select>
        </label>
        <label htmlFor="career-brand-color" className="grid gap-1 text-sm">
          {t("jobs.careerSite.brand")}
          <Input
            data-testid="career-brand-color"
            id="career-brand-color"
            value={document.theme.brand_primary_color}
            onChange={(event) => editTheme({ brand_primary_color: event.target.value })}
            pattern="#[0-9a-fA-F]{6}"
            required
            className="font-mono"
          />
        </label>
        <label className="grid gap-1 text-sm">
          {t("jobs.careerSite.font")}
          <select
            className="bg-card border-input shadow-control h-11 rounded-md border px-4 text-sm"
            data-testid="career-font-pair"
            value={document.theme.font_pair}
            onChange={(event) => {
              const font = fontPairs.find((pair) => pair === event.target.value);
              if (font) editTheme({ font_pair: font });
            }}
          >
            {fontPairs.map((pair) => (
              <option key={pair} value={pair}>
                {t(`jobs.careerSite.fonts.${pair}`)}
              </option>
            ))}
          </select>
        </label>
        <label htmlFor="career-logo-url" className="grid gap-1 text-sm">
          {t("jobs.careerSite.logo")}
          <Input
            type="url"
            data-testid="career-logo-url"
            id="career-logo-url"
            maxLength={2048}
            value={document.theme.logo_url ?? ""}
            onChange={(event) => editTheme({ logo_url: event.target.value || null })}
          />
          <span className="text-muted-foreground text-xs">{t("jobs.careerSite.logoNotice")}</span>
        </label>
      </div>
      <h3 className="font-display font-semibold">{t("jobs.careerSite.blocks")}</h3>
      {document.blocks.map((block, index) => (
        <div key={block.id ?? block.type} className="rounded-md border p-3" data-testid={`career-edit-${block.type}`}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-sm font-medium">{t(`jobs.careerSite.blockTypes.${block.type}`)}</span>
            <div className="ms-auto flex">
              <Button
                type="button"
                variant="ghost"
                size="icon"
                disabled={index === 0}
                onClick={() => move(index, -1)}
                aria-label={t("jobs.careerSite.moveUp")}
                data-testid={`career-up-${block.type}`}
              >
                <ArrowUp size={16} strokeWidth={1.75} aria-hidden="true" />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                disabled={index === document.blocks.length - 1}
                onClick={() => move(index, 1)}
                aria-label={t("jobs.careerSite.moveDown")}
                data-testid={`career-down-${block.type}`}
              >
                <ArrowDown size={16} strokeWidth={1.75} aria-hidden="true" />
              </Button>
              {isRemovableBlock(block.type) && (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  onClick={() => remove(index)}
                  aria-label={t("jobs.careerSite.removeSection", {
                    section: t(`jobs.careerSite.blockTypes.${block.type}`),
                  })}
                  data-testid={`career-remove-${block.type}`}
                >
                  <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
                </Button>
              )}
            </div>
          </div>
          <details
            className="mt-2"
            open={added === block.type || undefined}
            // The browser cannot point at a required field inside a closed block, so Save would do nothing.
            onInvalidCapture={(event) => {
              event.currentTarget.open = true;
            }}
          >
            <summary className="cursor-pointer text-sm">{t("jobs.careerSite.editText")}</summary>
            <Fields block={block} onChange={(next) => editBlock(index, next)} />
          </details>
        </div>
      ))}
      {missing.length > 0 && (
        <div className="grid gap-2" data-testid="career-add-section">
          <h4 className="text-sm font-medium">{t("jobs.careerSite.addSection")}</h4>
          <div className="flex flex-wrap gap-2">
            {missing.map((type) => (
              <Button
                key={type}
                type="button"
                variant="outline"
                size="sm"
                onClick={() => add(type)}
                data-testid={`career-add-${type}`}
              >
                <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
                {t(`jobs.careerSite.blockTypes.${type}`)}
              </Button>
            ))}
          </div>
        </div>
      )}
    </fieldset>
  );
}

function Fields({ block, onChange }: { block: CareerBlock; onChange: (block: CareerBlock) => void }) {
  const { t } = useTranslation();
  const prefix = useId();
  let fieldIndex = 0;
  // Only text properties of the typed block may be edited here. IDs, block types and icon names remain intact.
  function field(
    label: string,
    value: string,
    max: number,
    change: (value: string) => void,
    multiline = false,
    required = true,
  ) {
    const id = `${prefix}-${fieldIndex++}`;
    const props = {
      id,
      value,
      maxLength: max,
      required,
      onChange: (event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => change(event.target.value),
    };
    return (
      <label htmlFor={id} className="grid gap-1 text-sm">
        {label}
        {multiline ? <Textarea {...props} /> : <Input {...props} />}
      </label>
    );
  }
  const title =
    "title" in block
      ? field(t("jobs.careerSite.fields.title"), block.title, 80, (title) => onChange({ ...block, title }))
      : null;
  return (
    <div className="grid gap-3 pt-3">
      {title}
      {(() => {
        switch (block.type) {
          case "hero":
            return (
              <>
                {field(t("jobs.careerSite.fields.headline"), block.headline, 120, (headline) =>
                  onChange({ ...block, headline }),
                )}
                {field(
                  t("jobs.careerSite.fields.subheadline"),
                  block.subheadline,
                  300,
                  (subheadline) => onChange({ ...block, subheadline }),
                  false,
                  false,
                )}
                {field(t("jobs.careerSite.fields.button"), block.cta_label, 40, (cta_label) =>
                  onChange({ ...block, cta_label }),
                )}
              </>
            );
          case "cta_banner":
            return (
              <>
                {field(t("jobs.careerSite.fields.headline"), block.headline, 120, (headline) =>
                  onChange({ ...block, headline }),
                )}
                {field(t("jobs.careerSite.fields.button"), block.button_label, 40, (button_label) =>
                  onChange({ ...block, button_label }),
                )}
              </>
            );
          case "talent_pool_cta":
            return (
              <>
                {field(t("jobs.careerSite.fields.headline"), block.headline, 120, (headline) =>
                  onChange({ ...block, headline }),
                )}
                {field(t("jobs.careerSite.fields.description"), block.description, 300, (description) =>
                  onChange({ ...block, description }),
                )}
                {field(t("jobs.careerSite.fields.button"), block.button_label, 40, (button_label) =>
                  onChange({ ...block, button_label }),
                )}
              </>
            );
          case "open_roles_board":
            return (
              <>
                {(["country", "department"] as const).map((key) => (
                  <label key={key} className="flex items-center gap-2 text-sm">
                    <input
                      type="checkbox"
                      checked={block.filters[key]}
                      onChange={(event) =>
                        onChange({ ...block, filters: { ...block.filters, [key]: event.target.checked } })
                      }
                    />
                    {t(`jobs.careerSite.${key}`)}
                  </label>
                ))}
              </>
            );
          case "stats_strip":
            return block.items.map((item, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: Fixed-size items have no server IDs and are edited in place.
              <fieldset key={index} className="grid gap-2 border-t pt-2">
                {field(t("jobs.careerSite.fields.value"), item.value, 16, (value) =>
                  onChange({
                    ...block,
                    items: block.items.map((entry, position) => (position === index ? { ...entry, value } : entry)),
                  }),
                )}
                {field(t("jobs.careerSite.fields.label"), item.label, 60, (label) =>
                  onChange({
                    ...block,
                    items: block.items.map((entry, position) => (position === index ? { ...entry, label } : entry)),
                  }),
                )}
              </fieldset>
            ));
          case "hiring_process":
            return (
              <>
                {field(
                  t("jobs.careerSite.fields.subtitle"),
                  block.subtitle,
                  300,
                  (subtitle) => onChange({ ...block, subtitle }),
                  false,
                  false,
                )}
                {block.steps.map((step, index) => {
                  const edit = (patch: Partial<typeof step>) =>
                    onChange({
                      ...block,
                      steps: block.steps.map((entry, position) =>
                        position === index ? { ...entry, ...patch } : entry,
                      ),
                    });
                  return (
                    <fieldset key={step.step_number} className="grid gap-2 border-t pt-2">
                      {field(t("jobs.careerSite.fields.title"), step.title, 60, (title) => edit({ title }))}
                      {field(t("jobs.careerSite.fields.description"), step.description, 300, (description) =>
                        edit({ description }),
                      )}
                      {field(
                        t("jobs.careerSite.fields.duration"),
                        step.duration_hint,
                        40,
                        (duration_hint) => edit({ duration_hint }),
                        false,
                        false,
                      )}
                    </fieldset>
                  );
                })}
              </>
            );
          case "work_model_highlight":
            return (
              <>
                {field(t("jobs.careerSite.fields.summary"), block.model_summary, 300, (model_summary) =>
                  onChange({ ...block, model_summary }),
                )}
                {block.highlights.map((item, index) => {
                  const edit = (patch: Partial<typeof item>) =>
                    onChange({
                      ...block,
                      highlights: block.highlights.map((entry, position) =>
                        position === index ? { ...entry, ...patch } : entry,
                      ),
                    });
                  return (
                    // biome-ignore lint/suspicious/noArrayIndexKey: Fixed-size items have no server IDs and are edited in place.
                    <fieldset key={index} className="grid gap-2 border-t pt-2">
                      {field(t("jobs.careerSite.fields.title"), item.title, 60, (title) => edit({ title }))}
                      {field(t("jobs.careerSite.fields.description"), item.description, 300, (description) =>
                        edit({ description }),
                      )}
                    </fieldset>
                  );
                })}
              </>
            );
          case "culture_values":
          case "benefits_grid":
          case "problem_spaces":
            return block.items.map((item, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: Fixed-size items have no server IDs and are edited in place.
              <fieldset key={index} className="grid gap-2 border-t pt-2">
                {field(t("jobs.careerSite.fields.title"), item.title, 60, (title) =>
                  onChange({
                    ...block,
                    items: block.items.map((entry, position) => (position === index ? { ...entry, title } : entry)),
                  }),
                )}
                {field(t("jobs.careerSite.fields.description"), item.description, 300, (description) =>
                  onChange({
                    ...block,
                    items: block.items.map((entry, position) =>
                      position === index ? { ...entry, description } : entry,
                    ),
                  }),
                )}
              </fieldset>
            ));
          case "team_testimonials":
            return block.items.map((item, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: Fixed-size items have no server IDs and are edited in place.
              <fieldset key={index} className="grid gap-2 border-t pt-2">
                {field(
                  t("jobs.careerSite.fields.quote"),
                  item.quote,
                  500,
                  (quote) =>
                    onChange({
                      ...block,
                      items: block.items.map((entry, position) => (position === index ? { ...entry, quote } : entry)),
                    }),
                  true,
                )}
                {field(t("jobs.careerSite.fields.author"), item.author_name, 80, (author_name) =>
                  onChange({
                    ...block,
                    items: block.items.map((entry, position) =>
                      position === index ? { ...entry, author_name } : entry,
                    ),
                  }),
                )}
                {field(
                  t("jobs.careerSite.fields.role"),
                  item.author_role,
                  80,
                  (author_role) =>
                    onChange({
                      ...block,
                      items: block.items.map((entry, position) =>
                        position === index ? { ...entry, author_role } : entry,
                      ),
                    }),
                  false,
                  false,
                )}
              </fieldset>
            ));
          case "faq_accordion":
            return block.items.map((item, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: Fixed-size items have no server IDs and are edited in place.
              <fieldset key={index} className="grid gap-2 border-t pt-2">
                {field(t("jobs.careerSite.fields.question"), item.question, 200, (question) =>
                  onChange({
                    ...block,
                    items: block.items.map((entry, position) => (position === index ? { ...entry, question } : entry)),
                  }),
                )}
                {field(
                  t("jobs.careerSite.fields.answer"),
                  item.answer,
                  1000,
                  (answer) =>
                    onChange({
                      ...block,
                      items: block.items.map((entry, position) => (position === index ? { ...entry, answer } : entry)),
                    }),
                  true,
                )}
              </fieldset>
            ));
        }
      })()}
    </div>
  );
}
