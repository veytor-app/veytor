import { useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "./auth-card";
import { AuthLink } from "./auth-link";

/**
 * An emailed link the API refused, or one opened without its token (spec §11 S7 AC 2 and AC 3).
 * One message for every cause (unknown, expired, used, revoked, replaced), as the API gives one
 * answer for all of them, with the way forward: sign in, or ask for a new reset link.
 *
 * `missing`: the page has no token, as after a reload (`link-token.ts`). The link itself may well
 * work, so the card says to open it again.
 *
 * `unconfirmed`: this page sent the link before and lost the answer, so that attempt may be what
 * used the link. The card says so, and offers sign-in first.
 */
export function InvalidLinkCard({
  kind,
  unconfirmed = false,
  missing = false,
}: {
  kind: "invitation" | "reset";
  unconfirmed?: boolean;
  missing?: boolean;
}) {
  const { t } = useTranslation();
  const linkCopy =
    kind === "invitation"
      ? { title: t("auth.invalidLink.invitationTitle"), description: t("auth.invalidLink.invitationDescription") }
      : { title: t("auth.invalidLink.resetTitle"), description: t("auth.invalidLink.resetDescription") };
  const unconfirmedCopy =
    kind === "invitation"
      ? {
          title: t("auth.acceptInvitation.unconfirmedTitle"),
          description: t("auth.acceptInvitation.unconfirmedDescription"),
        }
      : {
          title: t("auth.resetPassword.unconfirmedTitle"),
          description: t("auth.resetPassword.unconfirmedDescription"),
        };
  const missingCopy = {
    title: t(kind === "invitation" ? "auth.missingLink.invitationTitle" : "auth.missingLink.resetTitle"),
    description: t("auth.missingLink.description"),
  };
  const copy = unconfirmed ? unconfirmedCopy : missing ? missingCopy : linkCopy;
  const message = unconfirmed
    ? t(kind === "invitation" ? "auth.acceptInvitation.unconfirmed" : "auth.resetPassword.unconfirmed")
    : t(missing ? "auth.missingLink.message" : "auth.invalidLink.message");

  return (
    <AuthCard
      testId="page-auth-invalid-link"
      title={copy.title}
      description={copy.description}
      footer={
        kind === "reset" ? (
          <AuthLink to="/auth/forgot-password" testId="auth-link-forgot-password">
            {t("auth.invalidLink.requestNewLink")}
          </AuthLink>
        ) : null
      }
    >
      <div role="alert" aria-live="assertive">
        <AuthNotice testId="invalid-link" {...(missing ? {} : { tone: "error" as const })}>
          <p>{message}</p>
        </AuthNotice>
      </div>
      <AuthLink to="/auth/sign-in" testId="auth-link-sign-in">
        {t("auth.invalidLink.signIn")}
      </AuthLink>
    </AuthCard>
  );
}
