import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { Building2, ChevronDown, LogOut } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { sessionQueryOptions, signOut } from "@/lib/session";

/**
 * Text that comes from the user's account, never from a locale bundle: it is not translated by
 * the app or by the browser (`translate="no"`), and the E2E string audit skips it.
 */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/**
 * The signed-in user's menu in the header (spec §11 S2, AC 5): display name, email, organization,
 * and "Sign out". Signing out ends the session in the API, forgets every cached answer, and opens
 * sign-in.
 */
export function UserMenu() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  // The route guard has already loaded the session; this reads it without asking again.
  const { data: me } = useQuery({ ...sessionQueryOptions(), refetchOnMount: false });
  const signOutMutation = useMutation({
    mutationFn: () => signOut(queryClient),
    // A new history entry: Back then returns to this page's URL, whose guard sends the signed-out
    // browser to sign-in again instead of showing it.
    onSuccess: () => navigate({ to: "/auth/sign-in" }),
  });

  // The app signs in with a session, so `user` is set; only an API key's `Me` has none.
  if (!me?.user) {
    return null;
  }
  const { user, organization } = me;

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          className="h-12 max-w-64 min-w-0 shrink gap-3 px-1.5 has-[>svg]:px-1.5 sm:pr-3"
          data-testid="user-menu"
          aria-label={t("shell.userMenu.trigger", { name: user.display_name })}
        >
          <PersonAvatar id={user.id} name={user.display_name} className="size-9" />
          <span className="hidden truncate xl:inline" {...USER_CONTENT}>
            {user.display_name}
          </span>
          <ChevronDown
            size={16}
            strokeWidth={1.75}
            aria-hidden="true"
            className="text-muted-foreground hidden xl:block"
          />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-80" data-testid="user-menu-content">
        <DropdownMenuLabel className="flex items-center gap-3 font-normal">
          <PersonAvatar id={user.id} name={user.display_name} />
          <span className="flex min-w-0 flex-col gap-0.5">
            <span data-testid="user-menu-name" className="truncate text-base font-semibold" {...USER_CONTENT}>
              {user.display_name}
            </span>
            <span data-testid="user-menu-email" className="text-muted-foreground truncate text-xs" {...USER_CONTENT}>
              {user.email}
            </span>
          </span>
        </DropdownMenuLabel>
        <DropdownMenuSeparator />
        <div className="flex items-start gap-3 px-3 py-2">
          <Building2
            size={16}
            strokeWidth={1.75}
            aria-hidden="true"
            className="text-muted-foreground mt-0.5 shrink-0"
          />
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="text-muted-foreground text-xs">{t("shell.userMenu.organization")}</span>
            <span data-testid="user-menu-organization" className="truncate text-sm" {...USER_CONTENT}>
              {organization.name}
            </span>
          </div>
        </div>
        <DropdownMenuSeparator />
        <DropdownMenuItem
          data-testid="sign-out"
          disabled={signOutMutation.isPending}
          onSelect={(event) => {
            // Keep the menu open until the API answers, so a failure can be shown here.
            event.preventDefault();
            signOutMutation.mutate();
          }}
        >
          <LogOut size={16} strokeWidth={1.75} aria-hidden="true" />
          {signOutMutation.isPending ? t("shell.userMenu.signingOut") : t("shell.userMenu.signOut")}
        </DropdownMenuItem>
        {signOutMutation.isError ? (
          <p role="alert" data-testid="sign-out-error" className="text-destructive px-2 py-1.5 text-xs font-medium">
            {t("shell.userMenu.signOutFailed")}
          </p>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
