import { type FormEvent, type ReactNode, useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { useJobLabels } from "@/components/jobs/job-labels";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { hasUnitPermission, useMe } from "@/lib/access";
import type { MeBusinessUnit } from "@/lib/active-business-unit";
import type { Candidate } from "@/lib/candidates";
import { jobProfileQueryOptions, SALARY_PERIODS } from "@/lib/jobs/api";
import { minorToInput, parseAmount } from "@/lib/jobs/money";
import { currencyExponent } from "@/lib/jobs/reference-data";
import {
  isJobPreferencesChanged,
  type JobPreferences,
  missingTalentConsents,
  resumeParsesQueryOptions,
  saveJobPreferences,
} from "@/lib/talent-membership";

/**
 * Whether the candidate is in the talent pool, with the reason when not (talent pool search and
 * rediscovery spec §9 S4 item 6), and their job preferences (§7.4).
 */
export function TalentPoolSection({ unit, candidate }: { unit: MeBusinessUnit; candidate: Candidate }) {
  const { t } = useTranslation();
  const me = useMe();
  // `null` when masked for the caller; nothing on file is an object with a `null` pay.
  const preferences = candidate.job_preferences;
  const editable = hasUnitPermission(me, unit.id, "candidates.manage") && candidate.masked_fields.length === 0;

  return (
    <section
      aria-labelledby="candidate-talent-pool-title"
      data-testid="candidate-talent-pool"
      className="bg-card text-card-foreground flex flex-col gap-4 rounded-md border p-5"
    >
      <h2 id="candidate-talent-pool-title" className="font-display text-base font-semibold tracking-tight">
        {t("talentPool.membership.title")}
      </h2>
      <Membership unit={unit} candidate={candidate} />
      {preferences ? (
        <JobPreferencesForm unit={unit} candidate={candidate} value={preferences} editable={editable} />
      ) : null}
    </section>
  );
}

function Membership({ unit, candidate }: { unit: MeBusinessUnit; candidate: Candidate }) {
  const { t } = useTranslation();
  const missing = missingTalentConsents(candidate);
  const parses = useQuery(resumeParsesQueryOptions(unit.id, candidate.id));
  const parsed = parses.data?.items.some((parse) => parse.status === "succeeded");

  const reasons = [
    ...missing.map((purpose) => ({
      id: purpose,
      text: t("talentPool.membership.noConsent", { purpose: t(`privacy.purposes.${purpose}.title`) }),
    })),
    ...(parsed === false ? [{ id: "resume", text: t("talentPool.membership.noResume") }] : []),
  ];
  let status: "out" | "checking" | "unknown" | "in" = "in";
  if (reasons.length > 0) {
    status = "out";
  } else if (parses.isPending) {
    status = "checking";
  } else if (parses.isError) {
    status = "unknown";
  }

  return (
    <div className="flex flex-col gap-1 text-sm" data-testid="candidate-talent-pool-status" data-status={status}>
      <p className={status === "in" ? "font-medium" : undefined}>{t(`talentPool.membership.${status}`)}</p>
      {reasons.length > 0 ? (
        <ul className="text-muted-foreground list-disc pl-5">
          {reasons.map((reason) => (
            <li key={reason.id} data-testid={`candidate-talent-pool-reason-${reason.id}`}>
              {reason.text}
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

function payInput(pay: JobPreferences["desired_pay"]): string {
  return pay ? minorToInput(pay.min_cents, currencyExponent(pay.currency) ?? 2) : "";
}

function JobPreferencesForm({
  unit,
  candidate,
  value,
  editable,
}: {
  unit: MeBusinessUnit;
  candidate: Candidate;
  value: JobPreferences;
  editable: boolean;
}) {
  const { t } = useTranslation();
  const labels = useJobLabels();
  const queryClient = useQueryClient();
  const profile = useQuery(jobProfileQueryOptions(candidate.country_code ?? unit.country_code));
  /** The preferences the fields were filled from: what differs from them is the user's change. */
  const [loaded, setLoaded] = useState(value);
  const pay = value.desired_pay;
  const [amount, setAmount] = useState(() => payInput(pay));
  const [currency, setCurrency] = useState(pay?.currency ?? unit.currency_code);
  const [period, setPeriod] = useState(pay?.period ?? "year");
  const [types, setTypes] = useState(value.contract_types);
  const [status, setStatus] = useState<"idle" | "saving" | "saved" | "invalid" | "failed" | "changed">("idle");

  /** A change makes the last save's line untrue. */
  const changed = () => setStatus("idle");

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const code = currency.trim().toUpperCase();
    const exponent = currencyExponent(code);
    let desired: JobPreferences["desired_pay"] = null;
    if (amount.trim()) {
      const parsed = exponent === undefined ? null : parseAmount(amount, exponent);
      if (!parsed?.ok) {
        setStatus("invalid");
        return;
      }
      desired = { min_cents: Number(parsed.minorUnits), currency: code, period };
    }
    setStatus("saving");
    try {
      const sent = await saveJobPreferences(queryClient, candidate, loaded, {
        desired_pay: desired,
        contract_types: types,
      });
      // The fields show what was saved, a colleague's parts included.
      setLoaded(sent);
      setAmount(payInput(sent.desired_pay));
      if (sent.desired_pay) {
        setCurrency(sent.desired_pay.currency);
        setPeriod(sent.desired_pay.period);
      }
      setTypes(sent.contract_types);
      setStatus("saved");
    } catch (error) {
      setStatus(isJobPreferencesChanged(error) ? "changed" : "failed");
    }
  };

  const disabled = !editable || status === "saving";
  // A change of country leaves types of the old pack stored. They are listed from the saved value,
  // so one that is unchecked stays in sight until the save.
  const packTypes = profile.data?.contract_types;
  const otherTypes = packTypes ? value.contract_types.filter((id) => !packTypes.some((type) => type.id === id)) : [];
  const contractType = (id: string, label: ReactNode) => (
    <Label key={id} className="font-normal">
      <Checkbox
        checked={types.includes(id)}
        disabled={disabled}
        onCheckedChange={(checked) => {
          setTypes(checked === true ? [...types, id] : types.filter((other) => other !== id));
          changed();
        }}
        data-testid={`job-preferences-contract-${id}`}
      />
      {label}
    </Label>
  );
  return (
    <form
      onSubmit={(event) => void submit(event)}
      className="flex flex-col gap-3 border-t pt-4"
      data-testid="job-preferences"
    >
      <h3 className="text-sm font-semibold">{t("talentPool.preferences.title")}</h3>
      <div className="grid gap-3 sm:grid-cols-3">
        <div className="flex flex-col gap-2">
          <Label htmlFor="preference-pay">{t("talentPool.preferences.pay")}</Label>
          <Input
            id="preference-pay"
            inputMode="decimal"
            value={amount}
            disabled={disabled}
            aria-invalid={status === "invalid" || undefined}
            onChange={(event) => {
              setAmount(event.target.value);
              changed();
            }}
            data-testid="job-preferences-pay"
          />
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor="preference-currency">{t("talentPool.preferences.currency")}</Label>
          <Input
            id="preference-currency"
            value={currency}
            maxLength={3}
            disabled={disabled}
            onChange={(event) => {
              setCurrency(event.target.value);
              changed();
            }}
            data-testid="job-preferences-currency"
          />
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor="preference-period">{t("talentPool.preferences.period")}</Label>
          <Select
            value={period}
            onValueChange={(next) => {
              setPeriod(next as typeof period);
              changed();
            }}
            disabled={disabled}
          >
            <SelectTrigger id="preference-period" className="w-full" data-testid="job-preferences-period">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {SALARY_PERIODS.map((option) => (
                <SelectItem key={option} value={option} data-testid={`job-preferences-period-${option}`}>
                  {labels.period(option)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      </div>
      <fieldset className="flex flex-wrap gap-x-4 gap-y-2">
        <legend className="mb-2 text-sm font-medium">{t("talentPool.preferences.contractTypes")}</legend>
        {profile.data?.contract_types.map((type) =>
          contractType(type.id, labels.contractType(profile.data.pack, type.id, type.label)),
        )}
        {otherTypes.map((id) =>
          contractType(
            id,
            <span>
              {labels.otherPackContractType(id)}{" "}
              <span className="text-muted-foreground">({t("talentPool.preferences.otherCountry")})</span>
            </span>,
          ),
        )}
      </fieldset>
      {editable ? (
        <div className="flex flex-wrap items-center gap-3">
          <Button type="submit" size="sm" disabled={disabled} data-testid="job-preferences-save">
            {t("talentPool.preferences.save")}
          </Button>
          <p role="status" className="text-muted-foreground text-sm" data-testid="job-preferences-status">
            {status === "idle" || status === "saving" ? null : t(`talentPool.preferences.${status}`)}
          </p>
        </div>
      ) : null}
    </form>
  );
}
