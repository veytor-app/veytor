//! Offline license keys (enterprise license spec §10, P1 to P7).

use std::collections::BTreeSet;
use std::sync::LazyLock;

use ats_core::extensions::license::{
    EnterpriseFeature, EnterpriseModule, LicenseGate, LicenseState, LicenseStatus, RejectReason,
    RejectedKey,
};
use ats_core::ids::OrganizationId;
use ats_ee::license::gate::EnterpriseLicenseGate;
use ats_ee::license::issue::{issue, keygen, public_key_from_text, sign};
use ats_ee::license::{PublicKey, verify};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use proptest::prelude::*;
use serde_json::{Value, json};
use uuid::Uuid;

const PRIVATE: &[u8] = include_bytes!("fixtures/test-license-private-key.pk8");
const PUBLIC: &str = include_str!("fixtures/test-license-key.pub");

static TRUSTED: LazyLock<[PublicKey; 1]> = LazyLock::new(|| {
    [PublicKey::test(
        public_key_from_text(PUBLIC).expect("the test public key"),
    )]
});
static FOREIGN: LazyLock<Vec<u8>> = LazyLock::new(|| keygen().expect("a key pair").0);

const ALL_MODULES: [&str; 5] = [
    "sso_saml",
    "white_label_rpo",
    "outcome_ledger",
    "enterprise_country_packs",
    "advanced_compliance_exports",
];

fn instant(second: i64) -> Timestamp {
    Timestamp::from_second(second).expect("a timestamp in range")
}

/// 2027-01-01T00:00:00Z.
const BASE: i64 = 1_798_761_600;
const DAY: i64 = 86_400;

fn organization(n: u128) -> OrganizationId {
    OrganizationId::from_uuid(Uuid::from_u128(0xc0de_0000 + n))
}

fn payload(license: u128, org: u128, issued: i64, expires: i64, modules: &[&str]) -> Value {
    json!({
        "license_id": Uuid::from_u128(license),
        "licensee": "Acme GmbH",
        "org_id": organization(org).as_uuid(),
        "tier": "enterprise",
        "max_seats": 25,
        "enabled_modules": modules,
        "issued_at": instant(issued).to_string(),
        "expires_at": instant(expires).to_string(),
    })
}

fn key_for(payload: &Value) -> String {
    issue(payload.to_string().as_bytes(), PRIVATE).expect("a valid payload")
}

static VALID_KEY: LazyLock<String> =
    LazyLock::new(|| key_for(&payload(1, 1, BASE, BASE + 365 * DAY, &ALL_MODULES)));

/// What the gate says of organization 1 with `keys`, less the rejected positions.
fn state_of_organization_one(keys: &str) -> (LicenseState, BTreeSet<EnterpriseModule>) {
    let gate = EnterpriseLicenseGate::new(keys, TRUSTED.as_slice());
    let status = gate.status(organization(1), instant(BASE + DAY));
    (
        status.state,
        status.active_modules().iter().copied().collect(),
    )
}

fn edit() -> impl Strategy<Value = String> {
    let key = VALID_KEY.clone();
    let len = key.len();
    let printable = proptest::char::range('!', '~');
    prop_oneof![
        (0..len, printable.clone()).prop_map({
            let key = key.clone();
            move |(at, with)| {
                let mut chars: Vec<char> = key.chars().collect();
                chars[at] = with;
                chars.into_iter().collect()
            }
        }),
        (0..=len, printable.clone()).prop_map({
            let key = key.clone();
            move |(at, with)| {
                let mut edited = key.clone();
                edited.insert(at, with);
                edited
            }
        }),
        // Whitespace inside the key; at either end it would be trimmed.
        (1..len, prop_oneof![Just(' '), Just('\n'), Just('\t')]).prop_map({
            let key = key.clone();
            move |(at, with)| {
                let mut edited = key.clone();
                edited.insert(at, with);
                edited
            }
        }),
        (0..len).prop_map({
            let key = key.clone();
            move |at| {
                let mut edited = key.clone();
                edited.remove(at);
                edited
            }
        }),
        (0..len).prop_map({
            let key = key.clone();
            move |to| key[..to].to_owned()
        }),
        (
            printable,
            proptest::collection::vec(proptest::char::range('!', '~'), 0..8)
        )
            .prop_map({
                let key = key.clone();
                move |(first, rest)| format!("{key}{first}{}", rest.into_iter().collect::<String>())
            }),
        (0..3_usize, 0..3_usize).prop_map({
            let key = key.clone();
            move |(a, b)| {
                let mut parts: Vec<&str> = key.split('.').collect();
                parts.swap(a, b);
                parts.join(".")
            }
        }),
        (0..3_usize).prop_map({
            let key = key.clone();
            move |at| {
                let mut parts: Vec<&str> = key.split('.').collect();
                parts.insert(at, parts[at]);
                parts.join(".")
            }
        }),
        (1..3_usize, 1..3_usize).prop_map({
            let key = key.clone();
            move |(segment, pads)| {
                let mut parts: Vec<String> = key.split('.').map(str::to_owned).collect();
                parts[segment].push_str(&"=".repeat(pads));
                parts.join(".")
            }
        }),
        (0..len).prop_map(move |at| {
            let mut chars: Vec<char> = key.chars().collect();
            let original = chars[at];
            chars[at] = if original.is_ascii_lowercase() {
                original.to_ascii_uppercase()
            } else {
                original.to_ascii_lowercase()
            };
            chars.into_iter().collect()
        }),
    ]
}

/// `count` different module names.
fn module_names(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("module_{n}")).collect()
}

/// Spec §5.2: a payload names at most 32 modules.
#[test]
fn a_payload_names_at_most_32_modules() {
    let verified = |count| {
        let mut value = payload(1, 1, BASE, BASE + DAY, &[]);
        value["enabled_modules"] = json!(module_names(count));
        let key = sign(value.to_string().as_bytes(), PRIVATE).expect("signs");
        verify(&key, TRUSTED.as_slice())
    };
    let license = verified(32).expect("32 modules");
    assert_eq!(license.details.unsupported_modules.len(), 32);
    assert_eq!(
        verified(33).map_err(|error| error.0),
        Err(RejectReason::InvalidPayload)
    );
}

/// A payload that breaks one rule of spec §5.2.
fn invalid_payload() -> impl Strategy<Value = Vec<u8>> {
    let valid = || payload(1, 1, BASE, BASE + DAY, &["sso_saml"]);
    let members = [
        "license_id",
        "licensee",
        "org_id",
        "tier",
        "max_seats",
        "enabled_modules",
        "issued_at",
        "expires_at",
    ];
    let wrong: Vec<(&str, Value)> = vec![
        ("license_id", json!("not-a-uuid")),
        ("license_id", json!(7)),
        ("org_id", json!("0199c0de000070008000000000000001")),
        ("licensee", json!("")),
        ("licensee", json!("x".repeat(201))),
        ("tier", json!("Enterprise")),
        ("tier", json!("x".repeat(33))),
        ("max_seats", json!(0)),
        ("max_seats", json!(1_000_001)),
        ("max_seats", json!(1.5)),
        ("max_seats", json!("5")),
        ("enabled_modules", json!("sso_saml")),
        ("enabled_modules", json!(["sso_saml", "sso_saml"])),
        ("enabled_modules", json!(["future", "future"])),
        ("enabled_modules", json!(["Bad-Name"])),
        ("enabled_modules", json!(module_names(33))),
        ("issued_at", json!("2027-01-01")),
        ("issued_at", json!("2027-01-01 00:00:00Z")),
        ("issued_at", json!("2027-01-01T00:00:00")),
        ("expires_at", json!(instant(BASE).to_string())),
        ("expires_at", json!(instant(BASE - 1).to_string())),
    ];
    prop_oneof![
        (0..members.len()).prop_map(move |at| {
            let mut value = valid();
            value
                .as_object_mut()
                .expect("an object")
                .remove(members[at]);
            value.to_string().into_bytes()
        }),
        proptest::sample::select(wrong).prop_map(move |(member, with)| {
            let mut value = valid();
            value[member] = with;
            value.to_string().into_bytes()
        }),
        // Invalid JSON, a JSON array of the members, and a repeated member.
        (1..50_usize).prop_map(move |cut| {
            let text = valid().to_string();
            text.as_bytes()[..text.len() - cut].to_vec()
        }),
        Just(
            json!([
                Uuid::from_u128(1),
                "Acme",
                Uuid::from_u128(2),
                "enterprise",
                1,
                [],
                instant(BASE).to_string(),
                instant(BASE + 1).to_string()
            ])
            .to_string()
            .into_bytes()
        ),
        Just(
            valid()
                .to_string()
                .replacen('{', r#"{"tier":"other","#, 1)
                .into_bytes()
        ),
        proptest::collection::vec(any::<u8>(), 0..200),
    ]
}

/// A key with the label the expectations are derived from.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Signed,
    Tampered,
    Malformed,
    Foreign,
}

#[derive(Debug, Clone, Copy)]
struct Label {
    kind: Kind,
    license: u128,
    org: u128,
    issued: i64,
    expires: i64,
    module: usize,
}

fn label() -> impl Strategy<Value = Label> {
    (
        prop_oneof![
            4 => Just(Kind::Signed),
            1 => Just(Kind::Tampered),
            1 => Just(Kind::Malformed),
            1 => Just(Kind::Foreign),
        ],
        any::<u128>(),
        0..3_u128,
        // Few values, so ties happen.
        0..3_i64,
        1..5_i64,
        0..ALL_MODULES.len(),
    )
        .prop_map(|(kind, license, org, issued, expires, module)| Label {
            kind,
            license,
            org,
            issued: BASE + issued * DAY,
            expires: BASE + (3 + expires) * DAY,
            module,
        })
}

fn key_of(label: Label) -> String {
    let value = payload(
        label.license,
        label.org,
        label.issued,
        label.expires,
        &[ALL_MODULES[label.module]],
    );
    match label.kind {
        Kind::Signed => key_for(&value),
        Kind::Tampered => {
            let mut edited = value.clone();
            edited["max_seats"] = json!(1_000_000);
            let original = key_for(&value);
            let signature = original.rsplit('.').next().expect("a signature");
            let payload = URL_SAFE_NO_PAD.encode(edited.to_string());
            format!("vtylic1.{payload}.{signature}")
        }
        Kind::Malformed => format!("vtylic2.{}", &key_for(&value)[8..]),
        Kind::Foreign => sign(value.to_string().as_bytes(), &FOREIGN).expect("signs"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// P1: no edit of a valid key verifies, or changes what the gate says.
    #[test]
    fn p1_tampered_keys(edited in edit()) {
        prop_assume!(edited.trim() != VALID_KEY.as_str());
        prop_assert!(verify(&edited, TRUSTED.as_slice()).is_err(), "{edited}");
        // A comma splits the variable into several entries. Only an entry that is the key
        // itself (a comma added at either end) still grants what the key grants.
        let kept = edited.split(',').any(|entry| entry.trim() == VALID_KEY.as_str());
        prop_assert_eq!(
            state_of_organization_one(&edited),
            state_of_organization_one(if kept { &VALID_KEY } else { "" })
        );
    }

    /// P1b: surrounding whitespace is trimmed; whitespace inside is malformed.
    #[test]
    fn p1b_trimming(before in "[ \t\r\n]{0,4}", after in "[ \t\r\n]{0,4}",
                    at in 1..VALID_KEY.len(), inside in "[ \t\r\n]{1,3}") {
        let padded = format!("{before}{}{after}", *VALID_KEY);
        prop_assert_eq!(
            verify(&padded, TRUSTED.as_slice()),
            verify(&VALID_KEY, TRUSTED.as_slice())
        );
        let mut split = VALID_KEY.clone();
        split.insert_str(at, &inside);
        prop_assert_eq!(
            verify(&split, TRUSTED.as_slice()).unwrap_err().0,
            RejectReason::Malformed
        );
    }

    /// P2: any input is an error, never a panic.
    #[test]
    fn p2_malformed_input(input in prop_oneof![
        proptest::collection::vec(any::<u8>(), 0..16_384)
            .prop_map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        any::<String>(),
        "vtylic1\\.[A-Za-z0-9_=-]{0,200}\\.[A-Za-z0-9_=-]{0,100}",
        "[a-z0-9]{0,8}(\\.[A-Za-z0-9_-]{0,90}){0,4}",
    ]) {
        prop_assert!(verify(&input, TRUSTED.as_slice()).is_err());
    }

    /// P3: any other signer is `bad_signature`, whatever the payload says.
    #[test]
    fn p3_foreign_signers(org in any::<u128>(), licensee in "\\PC{1,50}") {
        let mut value = payload(1, 1, BASE, BASE + DAY, &ALL_MODULES);
        value["licensee"] = json!(licensee);
        value["org_id"] = json!(Uuid::from_u128(org));
        let (private, _) = keygen().expect("a key pair");
        let key = sign(value.to_string().as_bytes(), &private).expect("signs");
        prop_assert_eq!(
            verify(&key, TRUSTED.as_slice()).unwrap_err().0,
            RejectReason::BadSignature
        );
    }

    /// P4 and P5: valid before `expires_at` with exactly the known modules, expired from it on,
    /// and nothing at all for another organization.
    #[test]
    fn p4_p5_expiry_and_binding(
        modules in proptest::sample::subsequence(ALL_MODULES.to_vec(), 0..=5),
        unknown in proptest::bool::ANY,
        offset in -3 * DAY..3 * DAY,
        other in 2..u128::from(u64::MAX),
    ) {
        let expires = BASE + 10 * DAY;
        let mut names = modules.clone();
        if unknown {
            names.push("future_module");
        }
        let gate = EnterpriseLicenseGate::new(
            &key_for(&payload(1, 1, BASE, expires, &names)),
            TRUSTED.as_slice(),
        );
        let now = instant(expires + offset);
        let status = gate.status(organization(1), now);
        let valid = offset < 0;
        prop_assert_eq!(
            status.state,
            if valid { LicenseState::Valid } else { LicenseState::Expired }
        );
        prop_assert_eq!(status.effective_edition().as_str(),
                        if valid { "enterprise" } else { "community" });
        for name in ALL_MODULES {
            let module = EnterpriseModule::parse(name).expect("a module");
            prop_assert_eq!(
                gate.allows(organization(1), EnterpriseFeature::Module(module), now),
                valid && modules.contains(&name)
            );
            prop_assert!(!gate.allows(organization(other), EnterpriseFeature::Module(module), now));
        }
        prop_assert_eq!(gate.allows(organization(1), EnterpriseFeature::Base, now), valid);
        prop_assert_eq!(gate.status(organization(other), now).state, LicenseState::Absent);
        prop_assert!(!gate.allows(organization(other), EnterpriseFeature::Base, now));
    }

    /// P6: for any mix of keys, what each organization gets follows from the labels alone.
    #[test]
    fn p6_mixed_lists(labels in proptest::collection::vec(label(), 0..12), day in 0..10_i64) {
        let keys: Vec<String> = labels.iter().copied().map(key_of).collect();
        let gate = EnterpriseLicenseGate::new(&keys.join(","), TRUSTED.as_slice());
        let now = instant(BASE + day * DAY);
        let rejected: Vec<RejectedKey> = labels
            .iter()
            .enumerate()
            .filter_map(|(index, label)| {
                let reason = match label.kind {
                    Kind::Signed => return None,
                    Kind::Tampered | Kind::Foreign => RejectReason::BadSignature,
                    Kind::Malformed => RejectReason::Malformed,
                };
                Some(RejectedKey { position: index + 1, reason })
            })
            .collect();
        for org in 0..3 {
            let expected = labels
                .iter()
                .filter(|label| matches!(label.kind, Kind::Signed) && label.org == org)
                .max_by_key(|label| (label.expires, label.issued, Uuid::from_u128(label.license)));
            let status: LicenseStatus = gate.status(organization(org), now);
            prop_assert_eq!(status.rejected_keys.to_vec(), rejected.clone());
            prop_assert_eq!(
                status.license.as_ref().map(|license| license.license_id),
                expected.map(|label| Uuid::from_u128(label.license))
            );
            let (state, modules) = match expected {
                None => (LicenseState::Absent, Vec::new()),
                Some(label) if instant(label.expires) <= now => (LicenseState::Expired, Vec::new()),
                Some(label) => (
                    LicenseState::Valid,
                    vec![EnterpriseModule::parse(ALL_MODULES[label.module]).expect("a module")],
                ),
            };
            prop_assert_eq!(status.state, state);
            prop_assert_eq!(status.active_modules().to_vec(), modules);
        }
    }

    /// P7: a signed payload that breaks a rule is `invalid_payload`.
    #[test]
    fn p7_signed_invalid_payloads(bytes in invalid_payload()) {
        let key = sign(&bytes, PRIVATE).expect("signs");
        prop_assert_eq!(
            verify(&key, TRUSTED.as_slice()).unwrap_err().0,
            RejectReason::InvalidPayload,
            "{}", String::from_utf8_lossy(&bytes)
        );
    }
}

#[test]
fn a_valid_key_verifies_with_its_fields() {
    let mut value = payload(
        9,
        1,
        BASE,
        BASE + DAY,
        &["future_b", "white_label_rpo", "sso_saml", "future_a"],
    );
    value["a_later_member"] = json!({"any": true});
    value["issued_at"] = json!("2027-01-01T01:00:00.5+01:00");
    let license = verify(&key_for(&value), TRUSTED.as_slice()).expect("verifies");
    assert_eq!(license.organization_id, organization(1));
    assert_eq!(license.details.license_id, Uuid::from_u128(9));
    assert_eq!(
        license.details.enabled_modules,
        [EnterpriseModule::SsoSaml, EnterpriseModule::WhiteLabelRpo]
    );
    assert_eq!(
        license.details.unsupported_modules,
        ["future_a", "future_b"]
    );
    assert!(license.details.test_license);
}

#[test]
fn a_key_over_8_kib_is_malformed_and_the_production_list_trusts_no_test_key() {
    let long = format!("vtylic1.{}.{}", "A".repeat(8200), "A".repeat(86));
    assert_eq!(
        verify(&long, TRUSTED.as_slice()).unwrap_err().0,
        RejectReason::Malformed
    );
    assert_eq!(
        verify(&VALID_KEY, &ats_ee::license::keys::production())
            .unwrap_err()
            .0,
        RejectReason::BadSignature
    );
}

#[test]
fn keys_beyond_the_64th_are_ignored() {
    let mut keys = vec!["junk"; 64];
    keys.push(VALID_KEY.as_str());
    let gate = EnterpriseLicenseGate::new(&keys.join(","), TRUSTED.as_slice());
    let status = gate.status(organization(1), instant(BASE));
    assert_eq!(status.state, LicenseState::Absent);
    assert_eq!(status.rejected_keys.len(), 64);
}
