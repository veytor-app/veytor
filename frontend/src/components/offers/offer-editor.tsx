import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { useErrorText } from "@/components/jobs/form-controls";
import { useJobLabels } from "@/components/jobs/job-labels";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import { jobProfileQueryOptions, jobQueryOptions } from "@/lib/jobs/api";
import { CURRENCY_CODES } from "@/lib/jobs/reference-data";
import { mayApproveOffers, membersQuery, type Offer, refreshOffers, updateOffer } from "@/lib/offers/api";
import { offerErrorKey, offerErrorWait } from "@/lib/offers/errors";
import { FORM_FIELDS, type OfferField, type OfferForm, offerBody, offerForm, offerPatch } from "@/lib/offers/form";
import { PLACEHOLDERS, previewLetter } from "@/lib/offers/letter";
import { fieldErrorKey } from "@/lib/server-errors";

import { LetterText, ReplacedNotice, useFormatAmount, useFormatDay } from "./offer-display";

const PERIODS = ["year", "month", "week", "day", "hour"] as const;

type Errors = Partial<Record<OfferField, string>>;

/** Server pointers as field errors; a pointer into a list belongs to the list's field. */
function useServerErrors() {
  const { i18n } = useTranslation();
  return (items: readonly { pointer: string; code?: string | undefined }[]): Errors => {
    const errors: Errors = {};
    for (const { pointer, code } of items) {
      const field = FORM_FIELDS.find((name) => pointer === `/${name}` || pointer.startsWith(`/${name}/`));
      if (field) errors[field] ??= fieldErrorKey(i18n, code);
    }
    return errors;
  };
}

export function OfferEditor({
  unit,
  job,
  offer,
  initialErrors,
  replaced,
  close,
}: {
  unit: string;
  job: string;
  offer: Offer;
  initialErrors: readonly { pointer: string; code?: string | undefined }[];
  replaced: boolean;
  close: () => void;
}) {
  const { t, i18n } = useTranslation();
  const me = useMe();
  const client = useQueryClient();
  const labels = useJobLabels();
  const errorText = useErrorText();
  const serverErrors = useServerErrors();
  const [initial] = useState<OfferForm>(() => offerForm(offer));
  const [form, setForm] = useState<OfferForm>(initial);
  const [errors, setErrors] = useState<Errors>(() => serverErrors(initialErrors));
  const detail = useQuery(jobQueryOptions(unit, job));
  const country = detail.data?.location.country_code;
  const profile = useQuery({ ...jobProfileQueryOptions(country ?? ""), enabled: Boolean(country) });
  // The preview speaks the letter's language, which is the job's, not the UI's.
  const language = detail.data?.language ?? i18n.language;
  const money = useFormatAmount(language);
  const day = useFormatDay(language);
  const members = useQuery(membersQuery(unit));
  const save = useMutation({
    mutationFn: (body: Parameters<typeof updateOffer>[2]) => updateOffer(unit, offer.id, body),
    networkMode: "always",
    onSuccess: async () => {
      await refreshOffers(client);
      close();
    },
    // The message names the offer's current status, so the offer is read again first.
    onError: async (error) => {
      await refreshOffers(client);
      if (isApiError(error)) setErrors(serverErrors(error.errors ?? []));
    },
  });

  const set = <K extends keyof OfferForm>(field: K, value: OfferForm[K]) => {
    setForm((current) => ({ ...current, [field]: value }));
    setErrors(({ [field as OfferField]: _cleared, ...rest }) => rest as Errors);
  };
  const submit = () => {
    const result = offerPatch(initial, form);
    if (result.ok) save.mutate(result.body);
    else setErrors(result.errors);
  };

  const pack = profile.data?.pack ?? "";
  const contractTypes = profile.data?.contract_types ?? [
    { id: offer.contract_type.id, label: offer.contract_type.label },
  ];
  const contractName = (id: string) =>
    labels.contractType(pack, id, contractTypes.find((type) => type.id === id)?.label);

  const letterT = i18n.getFixedT(language);
  const preview = () => {
    const parsed = offerBody({ ...form, expires_in_days: "1" });
    const amount = (value: number | null | undefined) => money(value, form.currency) ?? "";
    const body = parsed.ok ? parsed.body : {};
    const base = amount(body.base_salary_cents);
    return previewLetter(form.letter_body, {
      candidate_name: offer.candidate.full_name ?? "",
      job_title: detail.data?.title ?? "",
      organization_name: me?.organization.name ?? "",
      business_unit_name: me?.business_units.find((item) => item.id === unit)?.name ?? "",
      start_date: form.start_date ? day(form.start_date) : "",
      contract_type: labels.contractType(
        pack,
        form.contract_type,
        contractTypes.find((type) => type.id === form.contract_type)?.label,
        language,
      ),
      work_location: detail.data?.location.city ?? "",
      base_salary:
        base && form.salary_period
          ? letterT(`jobs.salaryPerPeriod.${form.salary_period as "year"}`, { amount: base })
          : base,
      sign_on_bonus: amount(body.sign_on_bonus_cents),
      variable_pay_target: amount(body.variable_pay_target_cents),
      additional_terms: form.additional_terms,
    });
  };

  const input = (field: OfferField & keyof OfferForm, props: React.ComponentProps<typeof Input> = {}) => (
    <FieldShell testId={`offer-${field}`} label={t(`offers.fields.${field}`)} error={errorText(errors[field])}>
      {(control) => (
        <Input
          {...control}
          {...props}
          className="font-mono"
          data-testid={`field-offer-${field}`}
          value={form[field] as string}
          onChange={(event) => set(field, event.target.value)}
        />
      )}
    </FieldShell>
  );
  const select = (
    field: "job_opening_id" | "contract_type" | "currency" | "salary_period",
    options: readonly { value: string; label: string }[],
  ) => (
    <FieldShell testId={`offer-${field}`} label={t(`offers.fields.${field}`)} error={errorText(errors[field])}>
      {(control) => (
        <Select value={form[field]} onValueChange={(value) => set(field, value)}>
          <SelectTrigger {...control} className="w-full" data-testid={`field-offer-${field}`}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {options.map((option) => (
              <SelectItem key={option.value} value={option.value} data-testid={`offer-${field}-option-${option.value}`}>
                {option.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
    </FieldShell>
  );

  const openings = (detail.data?.openings ?? [])
    .map((opening, index) => ({ opening, label: t("offers.opening.numbered", { number: index + 1 }) }))
    .filter(({ opening }) => opening.status === "open" || opening.id === offer.job_opening_id)
    .map(({ opening, label }) => ({ value: opening.id, label }));
  const eligible = (members.data?.members ?? []).filter(mayApproveOffers);
  const chosen = form.approver_user_ids;
  // Someone already named who may no longer approve keeps a checkbox, so they can be removed.
  const ineligible = members.isSuccess
    ? offer.approvers.filter(
        ({ user_id }) => chosen.includes(user_id) && !eligible.some((member) => member.user_id === user_id),
      )
    : [];

  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : close())}>
      <DialogContent
        data-testid="offer-editor"
        className="top-[5%] flex max-h-[90svh] flex-col overflow-hidden sm:max-w-4xl"
      >
        <div className="border-b px-5 py-4">
          <DialogTitle>{t("offers.editor.title")}</DialogTitle>
          <DialogDescription>{t("offers.editor.description")}</DialogDescription>
        </div>
        <form
          noValidate
          className="flex min-h-0 flex-col"
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <div className="space-y-5 overflow-y-auto px-5 py-4">
            <div className="grid gap-4 sm:grid-cols-2">
              {select("job_opening_id", openings)}
              {select(
                "contract_type",
                contractTypes.map((type) => ({ value: type.id, label: contractName(type.id) })),
              )}
              {input("start_date", { type: "date" })}
              {select(
                "currency",
                CURRENCY_CODES.map((code) => ({ value: code, label: code })),
              )}
              {input("base_salary_cents", { inputMode: "decimal" })}
              {select(
                "salary_period",
                PERIODS.map((period) => ({ value: period, label: labels.period(period) })),
              )}
              {input("sign_on_bonus_cents", { inputMode: "decimal" })}
              {input("variable_pay_target_cents", { inputMode: "decimal" })}
              {input("expires_in_days", { inputMode: "numeric" })}
            </div>
            <FieldShell
              testId="offer-additional_terms"
              label={t("offers.fields.additional_terms")}
              error={errorText(errors.additional_terms)}
            >
              {(control) => (
                <Textarea
                  {...control}
                  data-testid="field-offer-additional_terms"
                  value={form.additional_terms}
                  maxLength={5000}
                  onChange={(event) => set("additional_terms", event.target.value)}
                />
              )}
            </FieldShell>
            <div className="grid gap-4 md:grid-cols-2">
              <FieldShell
                testId="offer-letter_body"
                label={t("offers.fields.letter_body")}
                hint={t("offers.editor.placeholders", {
                  list: PLACEHOLDERS.map((name) => `{${name}}`).join(" "),
                  interpolation: { escapeValue: false },
                })}
                error={errorText(errors.letter_body)}
              >
                {(control) => (
                  <Textarea
                    {...control}
                    {...USER_CONTENT}
                    className="min-h-64"
                    data-testid="field-offer-letter_body"
                    value={form.letter_body}
                    maxLength={20000}
                    onChange={(event) => set("letter_body", event.target.value)}
                  />
                )}
              </FieldShell>
              <div className="flex min-w-0 flex-col gap-2">
                <Label>{t("offers.editor.preview")}</Label>
                <LetterText text={preview()} testId="offer-preview" />
                <p className="text-muted-foreground text-xs">{t("offers.editor.previewHint")}</p>
              </div>
            </div>
            <fieldset className="space-y-2" data-testid="offer-approver-picker">
              <legend className="mb-2 text-sm font-medium">{t("offers.fields.approver_user_ids")}</legend>
              <p className="text-muted-foreground text-xs">{t("offers.editor.approversHint")}</p>
              {members.isPending ? (
                <QueryLoading testId="offer-approvers-loading" label={t("offers.editor.approversLoading")} />
              ) : null}
              {members.isError ? (
                <QueryError
                  error={members.error}
                  testId="offer-approvers-error"
                  message={t("offers.editor.approversError")}
                  retryLabel={t("offers.retry")}
                  onRetry={() => void members.refetch()}
                />
              ) : null}
              {eligible.map((member) => (
                <Label key={member.user_id} className="flex items-center gap-2 font-normal">
                  <Checkbox
                    data-testid={`offer-approver-${member.user_id}`}
                    checked={chosen.includes(member.user_id)}
                    disabled={chosen.length >= 3 && !chosen.includes(member.user_id)}
                    onCheckedChange={(checked) =>
                      set(
                        "approver_user_ids",
                        checked === true ? [...chosen, member.user_id] : chosen.filter((id) => id !== member.user_id),
                      )
                    }
                  />
                  <bdi {...USER_CONTENT}>{member.display_name ?? member.email ?? member.user_id}</bdi>
                </Label>
              ))}
              {ineligible.map((approver) => (
                <Label key={approver.user_id} className="flex flex-wrap items-center gap-2 font-normal">
                  <Checkbox
                    data-testid={`offer-approver-${approver.user_id}`}
                    checked
                    onCheckedChange={() =>
                      set(
                        "approver_user_ids",
                        chosen.filter((id) => id !== approver.user_id),
                      )
                    }
                  />
                  <bdi {...USER_CONTENT}>{approver.display_name}</bdi>
                  <span className="text-destructive text-xs" data-testid="offer-approver-ineligible">
                    {t("offers.editor.ineligible")}
                  </span>
                </Label>
              ))}
              {errors.approver_user_ids ? (
                <p
                  role="alert"
                  data-testid="field-offer-approver_user_ids-error"
                  className="text-destructive text-xs font-medium"
                >
                  {errorText(errors.approver_user_ids)}
                </p>
              ) : null}
            </fieldset>
          </div>
          <div className="flex flex-wrap items-center justify-end gap-2 border-t px-5 py-3">
            {replaced ? <ReplacedNotice /> : null}
            {save.isError ? (
              <p role="alert" data-testid="offer-editor-error" className="text-destructive mr-auto text-sm font-medium">
                {t(offerErrorKey(save.error), {
                  status: t(`offers.statuses.${offer.status}`),
                  ...offerErrorWait(save.error),
                })}
              </p>
            ) : null}
            <Button type="button" variant="outline" data-testid="offer-editor-cancel" onClick={close}>
              {t("offers.actions.cancel")}
            </Button>
            <Button type="submit" data-testid="offer-editor-save" disabled={replaced || save.isPending}>
              {t("offers.actions.save")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
