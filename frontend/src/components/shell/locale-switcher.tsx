import { Languages } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { i18n as appI18n } from "@/lib/i18n";
import { isLocale, LOCALES, resolveLocale } from "@/lib/preferences";

export function LocaleSwitcher() {
  const { t, i18n } = useTranslation();
  const current = resolveLocale(i18n.resolvedLanguage ?? null);
  // Each locale is listed by its own name, taken from the locale bundles (i18n rule 3).
  const currentName = t(`locale.${current}`);

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="icon"
          data-testid="locale-switcher"
          data-locale={current}
          aria-label={t("locale.switcherLabel", { locale: currentName })}
        >
          <Languages size={18} strokeWidth={1.75} aria-hidden="true" />
          <span lang={current} className="sr-only">
            {currentName}
          </span>
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" data-testid="locale-menu">
        <DropdownMenuRadioGroup
          value={current}
          onValueChange={(value) => {
            if (isLocale(value)) {
              // A page in its content's language renders a copy of the app's instance. The choice is the app's.
              void appI18n.changeLanguage(value);
            }
          }}
        >
          {LOCALES.map((locale) => (
            <DropdownMenuRadioItem key={locale} value={locale} lang={locale} data-testid={`locale-option-${locale}`}>
              {t(`locale.${locale}`)}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
