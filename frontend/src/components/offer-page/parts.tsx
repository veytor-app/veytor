import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";

export function PrivacyLink({ href }: { href: string }) {
  const { t } = useTranslation();
  return (
    <a href={href} rel="noreferrer" data-testid="offer-privacy-link" className="text-sm underline underline-offset-4">
      {t("offerPage.privacy")}
    </a>
  );
}

export function Disclosure({ text }: { text: string }) {
  const { t } = useTranslation();
  return (
    <div className="space-y-2">
      <h3 className="text-sm font-medium">{t("offerPage.sign.disclosure")}</h3>
      <p data-testid="offer-disclosure" {...USER_CONTENT} className="text-muted-foreground text-sm whitespace-pre-line">
        {text}
      </p>
    </div>
  );
}
