---
status: proposed
---

# Permission labels on the Roles page

The Roles page shows the built-in grants from the role matrix in
`docs/specs/multi-tenant-workspaces.md` §6.2. When a translation is missing,
`PermissionName` displays the permission identifier. A person checking a
role can then see a name such as `spam.review` in place of the action it allows.

## Decision

The slice that adds or renames a permission supplies its labels in the same
change as the role matrix. This applies to backend slices too. The reviewed
matrix in `crates/ats-core/src/auth/permissions/role_matrix.snapshot` lists
the permission identifiers. For each identifier, the Roles page reads
`settings.roles.permissions.<id>` in both `frontend/src/locales/en-US.json`
and `frontend/src/locales/pt-BR.json`. Each dot in the identifier starts
another level of the translation object.

For example, `interviews.read` and `interviews.manage` need separate entries
under `settings.roles.permissions.interviews`. Each label describes what
the grant allows. The role matrix determines which roles have the grant.

## Verification

Before pushing a change to the permission set, regenerate the reviewed
snapshot with the backend test and run this check from the repository root:

```sh
pnpm --dir frontend test src/lib/permission-labels.test.ts
```

The test reads the snapshot and checks for a string in each locale. The
reviewer checks the wording against the grant. When a branch takes in a
new permission from another slice, run the check on the combined tree.
This catches missing translations without starting a database or browser.
