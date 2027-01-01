use std::collections::BTreeMap;

use proptest::prelude::*;

use super::*;
use crate::testing::spec_matrix;

fn unit_ids(n: usize) -> Vec<BusinessUnitId> {
    (0..n).map(|_| BusinessUnitId::new()).collect()
}

fn role() -> impl Strategy<Value = OrgRole> {
    prop::sample::select(OrgRole::ALL.to_vec())
}

fn unit_role() -> impl Strategy<Value = BusinessUnitRole> {
    prop::sample::select(BusinessUnitRole::ALL.to_vec())
}

/// AC 2: the snapshot of the matrix. Any change to [`MATRIX`] changes this file in review.
#[test]
fn the_matrix_matches_its_snapshot() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/auth/permissions/role_matrix.snapshot"
    );
    let rendered = render_matrix();
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(path, &rendered).expect("write the snapshot");
    }
    let committed = std::fs::read_to_string(path).expect("read the snapshot");
    assert_eq!(
        rendered, committed,
        "the role matrix changed; review it and run with UPDATE_SNAPSHOTS=1"
    );
}

#[test]
fn the_matrix_has_one_row_per_permission_in_the_spec_order() {
    let expected: Vec<Permission> = OrgPermission::ALL
        .into_iter()
        .map(Permission::Organization)
        .chain(
            UnitPermission::ALL
                .into_iter()
                .map(Permission::BusinessUnit),
        )
        .collect();
    let rows: Vec<Permission> = MATRIX.iter().map(|row| row.permission).collect();
    assert_eq!(rows, expected);
}

/// AC 3, one assertion per matrix row and principal kind: owners, admins, a member without a
/// membership, and a member with each business unit role, against the spec's table.
#[test]
fn every_row_grants_exactly_what_the_spec_table_says() {
    let [unit, other] = unit_ids(2).try_into().unwrap();
    for permission in OrgPermission::ALL {
        for org_role in [OrgRole::Owner, OrgRole::Admin] {
            assert_eq!(
                Permissions::for_user(org_role, &BTreeMap::new()).has(permission),
                spec_matrix::user_holds(org_role, &[], permission),
                "{org_role:?} {permission:?}"
            );
        }
        assert_eq!(
            Permissions::for_user(OrgRole::Member, &BTreeMap::new()).has(permission),
            spec_matrix::user_holds(OrgRole::Member, &[], permission),
            "member without membership, {permission:?}"
        );
        for role in BusinessUnitRole::ALL {
            let memberships = BTreeMap::from([(unit, role)]);
            assert_eq!(
                Permissions::for_user(OrgRole::Member, &memberships).has(permission),
                spec_matrix::user_holds(OrgRole::Member, &[role], permission),
                "member {role:?}, {permission:?}"
            );
        }
    }
    for permission in UnitPermission::ALL {
        for org_role in [OrgRole::Owner, OrgRole::Admin] {
            let held = Permissions::for_user(org_role, &BTreeMap::new());
            assert!(held.has_in(unit, permission), "{org_role:?} {permission:?}");
            assert_eq!(held.require_in(other, permission), Ok(()));
        }
        assert!(!Permissions::for_user(OrgRole::Member, &BTreeMap::new()).has_in(unit, permission));
        for role in BusinessUnitRole::ALL {
            let held = Permissions::for_user(OrgRole::Member, &BTreeMap::from([(unit, role)]));
            let expected = spec_matrix::unit_role_holds(role, permission);
            assert_eq!(
                held.has_in(unit, permission),
                expected,
                "{role:?} {permission:?}"
            );
            assert_eq!(
                held.require_in(unit, permission),
                if expected {
                    Ok(())
                } else {
                    Err(AuthError::Forbidden)
                }
            );
            // Never in a unit without the membership.
            assert_eq!(
                held.require_in(other, permission),
                Err(AuthError::Forbidden),
                "{role:?} {permission:?}"
            );
        }
    }
}

#[test]
fn require_answers_forbidden_exactly_when_the_permission_is_missing() {
    let member = Permissions::for_user(OrgRole::Member, &BTreeMap::new());
    assert_eq!(member.require(OrgPermission::OrganizationRead), Ok(()));
    assert_eq!(
        member.require(OrgPermission::BusinessUnitsManage),
        Err(AuthError::Forbidden)
    );
    let admin = Permissions::for_user(OrgRole::Admin, &BTreeMap::new());
    assert_eq!(admin.require(OrgPermission::BusinessUnitsManage), Ok(()));
    assert_eq!(
        admin.require(OrgPermission::OwnersManage),
        Err(AuthError::Forbidden)
    );
}

/// Offers, their emails, and stage automations read stored memberships, inert ones included
/// ([`Permissions::for_user`]). What they grant on, a reviewer does not hold.
#[test]
fn a_stored_reviewer_membership_gives_no_offer_and_no_automation_email() {
    let unit = BusinessUnitId::new();
    let stored = Permissions::for_user(
        OrgRole::Member,
        &BTreeMap::from([(unit, BusinessUnitRole::ClientReviewer)]),
    );
    // Who approves an offer, and who gets an offer email.
    for permission in [UnitPermission::OffersApprove, UnitPermission::OffersRead] {
        assert!(!stored.has_in(unit, permission), "{permission:?}");
    }
    // An archived unit's offers.
    assert!(!stored.has(OrgPermission::BusinessUnitsManage));
    // Automation and offer emails need this too. `applications.read` alone is held.
    assert!(!stored.has_in(unit, UnitPermission::CandidatesPiiRead));
    assert!(stored.has_in(unit, UnitPermission::ApplicationsRead));
}

#[test]
fn client_reviewers_alone_lose_the_directory_and_the_roles_page() {
    let [a, b] = unit_ids(2).try_into().unwrap();
    let only = Permissions::for_user(
        OrgRole::Member,
        &BTreeMap::from([(a, ClientReviewer), (b, ClientReviewer)]),
    );
    assert!(only.has(OrgPermission::OrganizationRead));
    assert!(!only.has(OrgPermission::UsersRead));
    assert!(!only.has(OrgPermission::RolesRead));
    let mixed = Permissions::for_user(
        OrgRole::Member,
        &BTreeMap::from([(a, ClientReviewer), (b, Interviewer)]),
    );
    assert!(mixed.has(OrgPermission::UsersRead));
    assert!(mixed.has(OrgPermission::RolesRead));
}

#[test]
fn inert_reviewer_memberships_grant_nothing_and_never_become_the_member_row() {
    let [a, b] = unit_ids(2).try_into().unwrap();
    let mut only = BTreeMap::from([(a, ClientReviewer), (b, ClientReviewer)]);
    let inert = Permissions::for_licensed_user(OrgRole::Member, &mut only, false);
    assert!(only.is_empty());
    assert!(inert.has(OrgPermission::OrganizationRead));
    assert!(!inert.has(OrgPermission::UsersRead));
    assert!(!inert.has(OrgPermission::RolesRead));
    assert_eq!(
        inert.visible_business_units(),
        BusinessUnitFilter::Only(BTreeSet::new())
    );

    let mut mixed = BTreeMap::from([(a, ClientReviewer), (b, Interviewer)]);
    let left = Permissions::for_licensed_user(OrgRole::Member, &mut mixed, false);
    assert_eq!(mixed, BTreeMap::from([(b, Interviewer)]));
    assert!(left.is_inert_in(a) && !left.is_inert_in(b));
    assert!(left.has(OrgPermission::UsersRead));
    assert!(left.has_in(b, UnitPermission::BusinessUnitRead));
    assert!(!left.has_in(a, UnitPermission::BusinessUnitRead));

    let mut licensed = BTreeMap::from([(a, ClientReviewer)]);
    let active = Permissions::for_licensed_user(OrgRole::Member, &mut licensed, true);
    assert!(active.has_in(a, UnitPermission::CandidatesRead));

    let unassigned = Permissions::for_licensed_user(OrgRole::Member, &mut BTreeMap::new(), false);
    assert!(unassigned.has(OrgPermission::UsersRead));
}

#[test]
fn visible_units_are_every_unit_for_owners_and_admins_and_the_memberships_otherwise() {
    let [a, b] = unit_ids(2).try_into().unwrap();
    assert_eq!(
        Permissions::for_user(OrgRole::Owner, &BTreeMap::new()).visible_business_units(),
        BusinessUnitFilter::All
    );
    assert_eq!(
        Permissions::for_api_key(&ApiKeyGrant::OrganizationAdmin).visible_business_units(),
        BusinessUnitFilter::All
    );
    let member = Permissions::for_user(
        OrgRole::Member,
        &BTreeMap::from([(a, Interviewer), (b, ClientReviewer)]),
    );
    assert_eq!(
        member.visible_business_units(),
        BusinessUnitFilter::Only(BTreeSet::from([a, b]))
    );
    assert_eq!(
        Permissions::for_user(OrgRole::Member, &BTreeMap::new()).visible_business_units(),
        BusinessUnitFilter::Only(BTreeSet::new())
    );
}

#[test]
fn api_keys_follow_the_spec_rules() {
    let [unit, other] = unit_ids(2).try_into().unwrap();
    let admin_key = Permissions::for_api_key(&ApiKeyGrant::OrganizationAdmin);
    for permission in OrgPermission::ALL {
        assert_eq!(
            admin_key.has(permission),
            spec_matrix::admin_key_holds(permission),
            "{permission:?}"
        );
    }
    for permission in UnitPermission::ALL {
        assert_eq!(
            admin_key.has_in(unit, permission),
            spec_matrix::key_may_hold_unit(permission),
            "{permission:?}"
        );
    }
    for role in [Recruiter, HiringManager, Interviewer] {
        let key = Permissions::for_api_key(&ApiKeyGrant::BusinessUnit {
            business_unit_id: unit,
            role,
        });
        for permission in OrgPermission::ALL {
            assert_eq!(
                key.has(permission),
                spec_matrix::unit_key_holds(permission),
                "{role:?} {permission:?}"
            );
        }
        for permission in UnitPermission::ALL {
            assert_eq!(
                key.has_in(unit, permission),
                spec_matrix::unit_role_holds(role, permission)
                    && spec_matrix::key_may_hold_unit(permission),
                "{role:?} {permission:?}"
            );
            assert!(!key.has_in(other, permission));
        }
        assert_eq!(
            key.visible_business_units(),
            BusinessUnitFilter::Only(BTreeSet::from([unit]))
        );
    }
}

#[test]
fn api_key_grants_in_the_matrix_agree_with_for_api_key() {
    let unit = BusinessUnitId::new();
    for row in &MATRIX {
        let grants = api_key_grants(row.permission);
        let admin_key = Permissions::for_api_key(&ApiKeyGrant::OrganizationAdmin);
        let holds = |held: &Permissions| match row.permission {
            Permission::Organization(p) => held.has(p),
            Permission::BusinessUnit(p) => held.has_in(unit, p),
        };
        assert_eq!(grants.contains(&"admin"), holds(&admin_key), "{row:?}");
        for role in [Recruiter, HiringManager, Interviewer] {
            let key = Permissions::for_api_key(&ApiKeyGrant::BusinessUnit {
                business_unit_id: unit,
                role,
            });
            assert_eq!(
                grants.contains(&role.as_str()),
                holds(&key),
                "{row:?} {role:?}"
            );
        }
    }
}

#[test]
fn business_unit_roles_round_trip_and_only_client_reviewer_is_enterprise() {
    for role in BusinessUnitRole::ALL {
        assert_eq!(BusinessUnitRole::parse(role.as_str()), Some(role));
        assert_eq!(
            role.edition() == Edition::Enterprise,
            role == ClientReviewer
        );
    }
    assert_eq!(BusinessUnitRole::parse("owner"), None);
}

/// Spec §9.1, the one rule for invitation, assignment, and acceptance: `client_reviewer` is
/// granted only with `white_label_rpo` and only in an external-client unit. Without the module
/// it is refused as an Enterprise feature in every unit; with it, in any other unit. Every
/// other role is always granted, in every unit.
#[test]
fn client_reviewer_is_granted_only_with_white_label_rpo_in_an_external_client_unit() {
    for role in BusinessUnitRole::ALL {
        for white_label_rpo in [false, true] {
            for external_client in [false, true] {
                let expected = match (role, white_label_rpo, external_client) {
                    (ClientReviewer, false, _) => Err(NotGrantable::EnterpriseOnly),
                    (ClientReviewer, true, false) => Err(NotGrantable::NotExternalClient),
                    _ => Ok(()),
                };
                assert_eq!(
                    role.grantable_in(white_label_rpo, external_client),
                    expected,
                    "{role:?}, white_label_rpo: {white_label_rpo}, external client: {external_client}"
                );
            }
        }
    }
}

proptest! {
    /// No key grant can approve an offer, so a person always signs off; an organization-wide
    /// `admin` key still reads and manages offers (offers spec §7.1).
    #[test]
    fn offer_approval_is_user_only(role in unit_role()) {
        let unit = BusinessUnitId::new();
        let admin = Permissions::for_api_key(&ApiKeyGrant::OrganizationAdmin);
        prop_assert!(admin.has_in(unit, UnitPermission::OffersRead));
        prop_assert!(admin.has_in(unit, UnitPermission::OffersManage));
        prop_assert!(!admin.has_in(unit, UnitPermission::OffersApprove));
        let grant = ApiKeyGrant::BusinessUnit { business_unit_id: unit, role };
        prop_assert!(!Permissions::for_api_key(&grant).has_in(unit, UnitPermission::OffersApprove));
        prop_assert!(api_key_grants(Permission::BusinessUnit(UnitPermission::OffersApprove)).is_empty());
    }

    /// No key grant can carry the permission that unlocks another panelist's evaluation.
    #[test]
    fn scorecard_content_permission_is_user_only(
        org_role in role(),
        role in unit_role(),
        organization_key in any::<bool>(),
    ) {
        let unit = BusinessUnitId::new();
        let grant = if organization_key {
            ApiKeyGrant::OrganizationAdmin
        } else {
            ApiKeyGrant::BusinessUnit { business_unit_id: unit, role }
        };
        prop_assert!(!Permissions::for_api_key(&grant).has_in(unit, UnitPermission::ScorecardsReadAll));
        let user = Permissions::for_user(org_role, &BTreeMap::from([(unit, role)]));
        prop_assert_eq!(
            user.has_in(unit, UnitPermission::ScorecardsReadAll),
            org_role != OrgRole::Member || matches!(role, Recruiter | HiringManager)
        );
        prop_assert!(api_key_grants(Permission::BusinessUnit(UnitPermission::ScorecardsReadAll)).is_empty());
    }

    /// No key grant can generate or publish a career site.
    #[test]
    fn career_site_permission_is_user_only(
        role in unit_role(),
        organization_key in any::<bool>(),
    ) {
        let unit = BusinessUnitId::new();
        let grant = if organization_key {
            ApiKeyGrant::OrganizationAdmin
        } else {
            ApiKeyGrant::BusinessUnit { business_unit_id: unit, role }
        };
        for permission in [UnitPermission::CareerSiteManage, UnitPermission::ReferralsCreate] {
            prop_assert!(!Permissions::for_api_key(&grant).has_in(unit, permission));
            prop_assert!(api_key_grants(Permission::BusinessUnit(permission)).is_empty());
        }
    }

    /// For random members with random memberships, every permission in every unit (their own
    /// and others) agrees with the spec's table.
    #[test]
    fn random_principals_agree_with_the_spec_table(
        org_role in role(),
        roles in prop::collection::vec(unit_role(), 0..4),
        probes in 1usize..3,
    ) {
        let units = unit_ids(roles.len() + probes);
        let memberships: BTreeMap<_, _> = units.iter().copied().zip(roles.iter().copied()).collect();
        let held = Permissions::for_user(org_role, &memberships);
        let membership_roles: Vec<_> = if org_role == OrgRole::Member { roles.clone() } else { Vec::new() };
        for permission in OrgPermission::ALL {
            prop_assert_eq!(
                held.has(permission),
                spec_matrix::user_holds(org_role, &membership_roles, permission)
            );
        }
        for unit in &units {
            let role = memberships.get(unit).copied().filter(|_| org_role == OrgRole::Member);
            for permission in UnitPermission::ALL {
                prop_assert_eq!(
                    held.has_in(*unit, permission),
                    spec_matrix::user_holds_in(org_role, role, permission)
                );
            }
        }
    }
}

/// Decision B4 (consent and privacy spec §7.10): no API key role carries `privacy.manage`, in
/// the role matrix itself (`GET /v1/roles` lists no key grant for it) and in what a key holds,
/// so AI audit chain verification and erasure are never open to an API key.
#[test]
fn no_api_key_role_carries_privacy_manage() {
    let manage = Permission::Organization(OrgPermission::PrivacyManage);
    assert!(
        api_key_grants(manage).is_empty(),
        "{:?}",
        api_key_grants(manage)
    );
    let row = MATRIX
        .iter()
        .find(|row| row.permission == manage)
        .expect("privacy.manage is in the matrix");
    assert!(api_key_grants(row.permission).is_empty());
    assert!(
        !Permissions::for_api_key(&ApiKeyGrant::OrganizationAdmin)
            .has(OrgPermission::PrivacyManage)
    );
    // `privacy.read` is the one an admin key does carry: verification needs more than it.
    assert!(
        Permissions::for_api_key(&ApiKeyGrant::OrganizationAdmin).has(OrgPermission::PrivacyRead)
    );
    for role in BusinessUnitRole::ALL {
        let key = Permissions::for_api_key(&ApiKeyGrant::BusinessUnit {
            business_unit_id: BusinessUnitId::new(),
            role,
        });
        assert!(!key.has(OrgPermission::PrivacyManage), "{role:?}");
    }
}

/// Job requisitions spec §7.2, S3 criterion 3: no API key grant carries `jobs.approve`, so a
/// person always opens the approval gate.
#[test]
fn no_api_key_grant_carries_jobs_approve() {
    let unit = BusinessUnitId::new();
    let mut grants = vec![ApiKeyGrant::OrganizationAdmin];
    grants.extend(BusinessUnitRole::ALL.map(|role| ApiKeyGrant::BusinessUnit {
        business_unit_id: unit,
        role,
    }));
    for grant in grants {
        let key = Permissions::for_api_key(&grant);
        assert!(!key.has_in(unit, UnitPermission::JobsApprove), "{grant:?}");
        assert!(
            !key.in_unit(unit).contains(&UnitPermission::JobsApprove),
            "{grant:?}"
        );
    }
    assert!(api_key_grants(Permission::BusinessUnit(UnitPermission::JobsApprove)).is_empty());
    assert!(!UnitPermission::JobsApprove.available_to_api_keys());
    // Users: owners, admins, and hiring managers hold it, in their units only.
    assert!(
        Permissions::for_user(OrgRole::Owner, &BTreeMap::new())
            .has_in(unit, UnitPermission::JobsApprove)
    );
    for role in BusinessUnitRole::ALL {
        let memberships = BTreeMap::from([(unit, role)]);
        let user = Permissions::for_user(OrgRole::Member, &memberships);
        assert_eq!(
            user.has_in(unit, UnitPermission::JobsApprove),
            role == HiringManager,
            "{role:?}"
        );
    }
}

/// A review that rejects needs both (spam spec §8.6), and no role has one without the other. A
/// role that breaks this needs a route test for "can dismiss but not reject".
#[test]
fn every_holder_of_spam_review_also_holds_applications_manage() {
    let unit = BusinessUnitId::new();
    let spam_review = MATRIX
        .iter()
        .find(|row| row.permission == Permission::BusinessUnit(UnitPermission::SpamReview))
        .unwrap();
    let manage = MATRIX
        .iter()
        .find(|row| row.permission == Permission::BusinessUnit(UnitPermission::ApplicationsManage))
        .unwrap();
    assert!(
        spam_review
            .organization_roles
            .iter()
            .all(|role| manage.organization_roles.contains(role))
    );
    for role in spam_review.business_unit_roles {
        let permissions = Permissions::for_user(OrgRole::Member, &BTreeMap::from([(unit, *role)]));
        assert!(
            permissions.has_in(unit, UnitPermission::ApplicationsManage),
            "{role:?}"
        );
    }
}
