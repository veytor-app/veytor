import { useState } from "react";

import { Link } from "@tanstack/react-router";

import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { isApiError } from "@/lib/api-client";
import { timeZones } from "@/lib/booking-page";
import { CANDIDATE_LOCALES, candidateKeyConflicts } from "@/lib/candidates";

import { type ImportProfile, importProfile, type Scope, useSourcingWrite } from "./api";
import { Choice, useWriteErrors } from "./fields";

const inputs = [
  "full_name",
  "email",
  "phone",
  "phone_country_code",
  "linkedin_url",
  "country_code",
  "tax_id",
  "current_title",
  "current_company",
  "headline",
  "profile_url",
  "source_label",
] as const;
type InputName = (typeof inputs)[number];

export function ImportDialog({
  scope,
  country,
  close,
  onImported,
}: {
  scope: Scope;
  country: string;
  close: () => void;
  onImported: () => void;
}) {
  const { t, i18n } = useTranslation();
  const [skills, setSkills] = useState<string[]>([]);
  const [zonesOpen, setZonesOpen] = useState(false);
  const [zone, setZone] = useState("");
  const [locale, setLocale] = useState(CANDIDATE_LOCALES.find((item) => item === i18n.language) ?? "en-US");
  const form = useForm<Record<InputName, string> & { skill: string }>();
  const write = useSourcingWrite(scope, (body: ImportProfile) => importProfile(scope, body), onImported);
  const { field, conflict, message } = useWriteErrors(write.error);
  const conflicts = isApiError(write.error) ? candidateKeyConflicts(write.error) : [];
  const code = form.watch("country_code")?.trim().toUpperCase() || country;
  const kind = code === "BR" ? "cpf" : code === "US" ? "ssn" : undefined;
  function addSkill() {
    const value = form.getValues("skill")?.trim();
    if (value && !skills.some((item) => item.toLowerCase() === value.toLowerCase())) setSkills([...skills, value]);
    form.setValue("skill", "");
  }
  function submit(values: Record<InputName, string> & { skill: string }) {
    const { tax_id, skill, ...rest } = values;
    const allSkills = [...skills, ...(skill?.trim() ? [skill.trim()] : [])];
    if (tax_id?.trim() && !kind) {
      form.setError("tax_id", { message: t("sourcing.unsupportedTax") });
      return;
    }
    const body: ImportProfile = {
      job_id: scope.job_id,
      full_name: values.full_name.trim(),
      locale,
      ...(zone && { timezone: zone }),
      ...(allSkills.length && { skills: allSkills }),
      ...(tax_id?.trim() && kind && { tax_id: { value: tax_id.trim(), kind } }),
    };
    for (const key of inputs) {
      if (key !== "tax_id" && rest[key]?.trim()) body[key] = rest[key].trim();
      if (key === "country_code" && body.country_code) body.country_code = code;
    }
    write.mutate(body);
  }
  function input(name: InputName) {
    const registration = form.register(name);
    const holder = conflicts.find((item) => item.field === name);
    return (
      <div key={name} className="min-w-0">
        <FieldShell
          label={t(`sourcing.${name}`)}
          testId={`sourcing-${name}`}
          error={form.formState.errors[name]?.message ?? field(`/${name}`)}
          hint={
            name === "tax_id" ? kind?.toUpperCase() : name === "source_label" ? t("sourcing.sourceHint") : undefined
          }
        >
          {(control) => (
            <Input
              {...control}
              {...registration}
              autoComplete="off"
              data-testid={`sourcing-${name}`}
              required={name === "full_name"}
              onChange={(event) => {
                form.clearErrors(name);
                void registration.onChange(event);
              }}
            />
          )}
        </FieldShell>
        {holder && (
          <Link
            to="/candidates/$candidateId"
            params={{ candidateId: holder.candidateId }}
            data-testid={`sourcing-holder-${name}`}
            className="text-primary underline"
          >
            {t("sourcing.holder")}
          </Link>
        )}
      </div>
    );
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !write.isPending) close();
      }}
    >
      <DialogContent className="p-5 sm:max-w-xl" data-testid="sourcing-import-dialog">
        <DialogTitle>{t("sourcing.import")}</DialogTitle>
        <DialogDescription>{t("sourcing.keys")}</DialogDescription>
        <form onSubmit={form.handleSubmit(submit)} className="grid min-w-0 gap-4">
          <fieldset disabled={write.isPending} className="grid min-w-0 gap-4 sm:grid-cols-2">
            {inputs.map(input)}
            <Choice
              id="locale"
              label={t("sourcing.locale")}
              options={CANDIDATE_LOCALES}
              value={locale}
              change={setLocale}
              display={(item) => t(`jobs.languages.${item}`)}
              error={field("/locale")}
            />
            <FieldShell testId="sourcing-timezone" label={t("sourcing.timezone")} error={field("/timezone")}>
              {(control) => (
                <Popover open={zonesOpen} onOpenChange={setZonesOpen}>
                  <PopoverTrigger asChild>
                    <Button
                      {...control}
                      variant="outline"
                      data-testid="sourcing-timezone"
                      className="justify-start truncate"
                    >
                      {zone || t("sourcing.zone")}
                    </Button>
                  </PopoverTrigger>
                  <PopoverContent>
                    <Command>
                      <CommandInput data-testid="sourcing-zone-search" placeholder={t("sourcing.zone")} />
                      <CommandList>
                        <CommandEmpty>{t("sourcing.none")}</CommandEmpty>
                        {timeZones("UTC").map((item) => (
                          <CommandItem
                            key={item}
                            value={item}
                            data-testid={`sourcing-zone-${item}`}
                            onSelect={() => {
                              setZone(item);
                              setZonesOpen(false);
                            }}
                          >
                            {item}
                          </CommandItem>
                        ))}
                      </CommandList>
                    </Command>
                  </PopoverContent>
                </Popover>
              )}
            </FieldShell>
            <div className="grid gap-2 sm:col-span-2">
              <FieldShell label={t("sourcing.skills")} testId="sourcing-skills" error={field("/skills")}>
                {(control) => (
                  <div className="flex gap-2">
                    <Input
                      {...control}
                      data-testid="sourcing-skills"
                      {...form.register("skill")}
                      onKeyDown={(event) => {
                        if (event.key === "Enter" && !event.nativeEvent.isComposing) {
                          event.preventDefault();
                          addSkill();
                        }
                      }}
                    />
                    <Button type="button" variant="outline" data-testid="sourcing-add-skill" onClick={addSkill}>
                      {t("sourcing.add")}
                    </Button>
                  </div>
                )}
              </FieldShell>
              <div className="flex flex-wrap gap-2">
                {skills.map((value, index) => (
                  <Button
                    size="xs"
                    variant="secondary"
                    key={value}
                    type="button"
                    data-testid={`sourcing-skill-${index}`}
                    onClick={() => setSkills(skills.filter((item) => item !== value))}
                    aria-label={`${t("sourcing.remove")} ${value}`}
                  >
                    {value} ×
                  </Button>
                ))}
              </div>
            </div>
          </fieldset>
          {message && (
            <p
              role="alert"
              className="text-destructive"
              data-testid={conflict ? "sourcing-conflict" : "sourcing-error"}
            >
              {message}
            </p>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              disabled={write.isPending}
              onClick={close}
              data-testid="sourcing-cancel"
            >
              {t("sourcing.cancel")}
            </Button>
            <Button disabled={write.isPending} data-testid="sourcing-submit">
              {t("sourcing.import")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
