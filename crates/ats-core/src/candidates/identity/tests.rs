use proptest::prelude::*;

use super::*;
use crate::country_packs::{CountryCode, CountryPackRegistry};

fn country(code: &str) -> CountryCode {
    CountryCode::parse(code).unwrap()
}

#[test]
fn every_spelling_of_a_phone_gives_one_stored_value() {
    let br = Some(country("BR"));
    for spelling in [
        "+55 11 98765-4321",
        "0055 (11) 98765.4321",
        "011 98765-4321",
        "(11) 98765-4321",
        "11987654321",
        "+5511987654321",
    ] {
        assert_eq!(
            normalize_phone(spelling, br).as_deref(),
            Ok("+5511987654321"),
            "{spelling}"
        );
    }
    assert_eq!(
        normalize_phone("1 (415) 555-0123", Some(country("US"))).as_deref(),
        Ok("+14155550123")
    );
    assert_eq!(
        normalize_phone("030 1234567", Some(country("DE"))),
        Ok("+49301234567".to_owned())
    );
}

#[test]
fn a_national_number_needs_a_country_with_a_calling_code() {
    assert_eq!(
        normalize_phone("11987654321", None),
        Err(PhoneError::CountryRequired)
    );
    // Antarctica has no plan in any pack: the number must be international.
    assert_eq!(
        normalize_phone("11987654321", Some(country("AQ"))),
        Err(PhoneError::CountryRequired)
    );
    assert_eq!(
        normalize_phone("+672 1 23456", Some(country("AQ"))).as_deref(),
        Ok("+672123456")
    );
}

#[test]
fn a_phone_with_other_characters_or_a_bad_length_is_invalid() {
    for bad in [
        "",
        "+",
        "+0123456",
        "+1",
        "+1234567890123456",
        "+55 11 9x",
        "abc",
    ] {
        assert_eq!(
            normalize_phone(bad, Some(country("BR"))),
            Err(PhoneError::Invalid),
            "{bad:?}"
        );
    }
}

#[test]
fn every_committed_phone_plan_is_well_formed() {
    for code in CountryCode::all() {
        if let Some(plan) = CountryPackRegistry::phone_plan(code) {
            assert!(!plan.calling_code.is_empty(), "{code}");
        }
    }
    assert!(CountryPackRegistry::phone_plan(country("BR")).is_some());
    assert!(CountryPackRegistry::phone_plan(country("DE")).is_some());
    assert!(CountryPackRegistry::phone_plan(country("JP")).is_some());
}

#[test]
fn linkedin_forms_have_one_canonical_form() {
    for spelling in [
        "https://www.linkedin.com/in/ana-souza",
        "http://linkedin.com/in/ana-souza/",
        "https://br.linkedin.com/in/Ana-Souza?trk=public",
        "https://www.linkedin.com/in/ana-souza/pt-br#about",
        "HTTPS://WWW.LINKEDIN.COM/in/ana-souza",
        "  https://www.linkedin.com/in/ana%2Dsouza  ",
    ] {
        assert_eq!(
            normalize_linkedin_url(spelling).as_deref(),
            Ok("https://www.linkedin.com/in/ana-souza"),
            "{spelling}"
        );
    }
    assert_eq!(
        normalize_linkedin_url("https://www.linkedin.com/in/jo%C3%A3o-silva").as_deref(),
        Ok("https://www.linkedin.com/in/joão-silva")
    );
}

#[test]
fn linkedin_pages_that_are_not_profiles_are_refused() {
    for bad in [
        "https://www.linkedin.com/company/acme",
        "https://www.linkedin.com/school/mit",
        "https://www.linkedin.com/posts/ana_x-123",
        "https://www.linkedin.com/pub/ana-souza/1/2/3",
        "https://evil.example.com/in/ana-souza",
        "https://linkedin.com.evil.example/in/ana-souza",
        "https://user@www.linkedin.com/in/ana-souza",
        "https://www.linkedin.com:8443/in/ana-souza",
        "https://www.linkedin.com/in/ab",
        "https://www.linkedin.com/in/ana_souza",
        "https://www.linkedin.com/in/",
        "https://www.linkedin.com/in/ana-souza/extra/segments",
        "ftp://www.linkedin.com/in/ana-souza",
        "www.linkedin.com/in/ana-souza",
        "https://abc.linkedin.com/in/ana-souza",
        "",
    ] {
        assert!(normalize_linkedin_url(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_person_tax_id_is_validated_by_its_pack() {
    let valid = normalize_person_tax_id(country("BR"), "cpf", "390.533.447-05").unwrap();
    assert_eq!(valid.kind().as_str(), "cpf");
    assert_eq!(valid.normalized(), "39053344705");
    assert!(!format!("{valid:?}").contains("39053344705"));
    assert_eq!(
        normalize_person_tax_id(country("BR"), "cpf", "390.533.447-06").unwrap_err(),
        crate::country_packs::TaxIdError::InvalidChecksum
    );
    // An organization kind, an unknown kind, and a kind of another country are not person kinds.
    for kind in ["cnpj", "nope", "ssn"] {
        assert_eq!(
            normalize_person_tax_id(country("BR"), kind, "390.533.447-05").unwrap_err(),
            crate::country_packs::TaxIdError::UnsupportedKind,
            "{kind}"
        );
    }
}

#[test]
fn digests_depend_on_the_key_the_organization_and_the_purpose() {
    let a = DigestKeys::parse_for_tests("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
    let b = DigestKeys::parse_for_tests("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=").unwrap();
    let org1 = crate::ids::OrganizationId::new();
    let org2 = crate::ids::OrganizationId::new();
    let base = a.tax_id_digest(org1, "cpf", "39053344705");
    assert_eq!(base, a.tax_id_digest(org1, "cpf", "39053344705"));
    assert_ne!(base, b.tax_id_digest(org1, "cpf", "39053344705"));
    assert_ne!(base, a.tax_id_digest(org2, "cpf", "39053344705"));
    assert_ne!(base, a.tax_id_digest(org1, "ssn", "39053344705"));
    // Length-prefixed fields: moving a character from one field to the next changes the digest.
    assert_ne!(
        a.tax_id_digest(org1, "ab", "c"),
        a.tax_id_digest(org1, "a", "bc")
    );
    // One purpose cannot stand in for another.
    assert_ne!(
        a.tax_id_digest(org1, "email", "ana@example.com").as_bytes(),
        a.proof_key_digest(org1, ProofKind::Email, "ana@example.com")
            .as_bytes()
    );
    assert_eq!(format!("{base:?}"), "Digest([REDACTED])");
    assert_eq!(format!("{a:?}"), "DigestKeys([REDACTED])");
}

#[test]
fn the_digest_key_must_be_32_base64_bytes() {
    for bad in [
        "",
        "not base64!",
        "AAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    ] {
        assert!(DigestKeys::parse_for_tests(bad).is_err(), "{bad:?}");
    }
}

proptest! {
    #[test]
    fn phone_normalization_is_idempotent(input in "[+0-9 .()-]{0,24}") {
        for default in [None, Some(country("BR")), Some(country("US")), Some(country("DE"))] {
            if let Ok(once) = normalize_phone(&input, default) {
                prop_assert_eq!(normalize_phone(&once, default), Ok(once.clone()));
                prop_assert!(crate::candidates::is_e164(&once));
            }
        }
    }

    #[test]
    fn a_national_number_in_any_spelling_gives_one_value(
        area in 11u32..99, rest in 10_000_000u32..99_999_999,
        zero in proptest::bool::ANY, separator in prop::sample::select(vec![" ", "-", ".", ""]),
    ) {
        let plain = format!("{area}{rest}");
        let spelled = format!("{}({area}){separator}{rest}", if zero { "0" } else { "" });
        let br = Some(country("BR"));
        prop_assert_eq!(normalize_phone(&plain, br), normalize_phone(&spelled, br));
    }

    #[test]
    fn linkedin_normalization_is_idempotent(
        slug in "[A-Za-z0-9-]{3,40}", host in prop::sample::select(vec!["www.linkedin.com", "linkedin.com", "br.linkedin.com"]),
        scheme in prop::sample::select(vec!["http", "https"]), suffix in prop::sample::select(vec!["", "/", "/pt-br", "?x=1", "#a"]),
    ) {
        let url = format!("{scheme}://{host}/in/{slug}{suffix}");
        let once = normalize_linkedin_url(&url).unwrap();
        prop_assert_eq!(normalize_linkedin_url(&once), Ok(once.clone()));
        prop_assert_eq!(once, format!("https://www.linkedin.com/in/{}", slug.to_lowercase()));
    }

    #[test]
    fn linkedin_normalization_never_panics_and_is_idempotent_on_any_input(input in "\\PC{0,60}") {
        if let Ok(once) = normalize_linkedin_url(&input) {
            prop_assert_eq!(normalize_linkedin_url(&once), Ok(once.clone()));
        }
    }

    #[test]
    fn email_normalization_is_idempotent(input in "[A-Za-z0-9._+-]{1,12}@[A-Za-z0-9-]{1,10}\\.[A-Za-z]{2,5}") {
        if let Some(once) = normalize_email(&input) {
            prop_assert_eq!(normalize_email(&once), Some(once.clone()));
        }
    }

    #[test]
    fn tax_id_normalization_is_idempotent(digits in "[0-9]{11}") {
        if let Ok(once) = normalize_person_tax_id(country("BR"), "cpf", &digits) {
            let again = normalize_person_tax_id(country("BR"), "cpf", once.normalized()).unwrap();
            prop_assert_eq!(again.normalized(), once.normalized());
        }
    }
}

mod challenge_code {
    use crate::ids::OrganizationId;
    use crate::testing::digest_keys;

    #[test]
    fn the_code_is_six_digits_and_a_pure_function_of_its_inputs() {
        let keys = digest_keys();
        let (org, id, nonce) = (OrganizationId::new(), uuid::Uuid::new_v4(), [7u8; 16]);
        let code = keys.challenge_code(org, id, &nonce);
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(code, keys.challenge_code(org, id, &nonce));
    }

    #[test]
    fn the_code_depends_on_the_organization_the_challenge_and_the_nonce() {
        let keys = digest_keys();
        let (org, id, nonce) = (OrganizationId::new(), uuid::Uuid::new_v4(), [7u8; 16]);
        let base = keys.challenge_code(org, id, &nonce);
        let others = [
            keys.challenge_code(OrganizationId::new(), id, &nonce),
            keys.challenge_code(org, uuid::Uuid::new_v4(), &nonce),
            keys.challenge_code(org, id, &[8u8; 16]),
        ];
        // A 6-digit code can collide by chance; three independent changes colliding with the base
        // at once is a 10^-18 event.
        assert!(others.iter().any(|other| *other != base));
    }

    #[test]
    fn the_handle_is_not_the_code_and_differs_per_challenge() {
        let keys = digest_keys();
        let (org, id, nonce) = (OrganizationId::new(), uuid::Uuid::new_v4(), [7u8; 16]);
        let handle = keys.recovery_handle(org, id, &nonce);
        assert_eq!(handle.hash(), keys.recovery_handle(org, id, &nonce).hash());
        assert_ne!(
            handle.hash(),
            keys.recovery_handle(org, uuid::Uuid::new_v4(), &nonce)
                .hash()
        );
        assert_ne!(handle.expose(), keys.challenge_code(org, id, &nonce));
        assert!(crate::auth::link_token::LinkToken::parse(handle.expose()).is_some());
    }
}

fn knockout_question((id, question, yes): &(u128, String, bool)) -> crate::jobs::KnockoutQuestion {
    crate::jobs::KnockoutQuestion {
        id: uuid::Uuid::from_u128(*id),
        question: question.clone(),
        disqualifying_answer: if *yes {
            crate::jobs::DisqualifyingAnswer::Yes
        } else {
            crate::jobs::DisqualifyingAnswer::No
        },
    }
}

proptest! {
    /// The revision changes when a question is added, removed, reordered, reworded, or has its
    /// polarity changed, and differs between organizations.
    #[test]
    fn a_form_revision_follows_the_question_set(
        raw in proptest::collection::vec((any::<u128>(), "[a-z ?]{1,30}", any::<bool>()), 1..=10),
        index in any::<proptest::sample::Index>(),
    ) {
        let questions: Vec<_> = raw.iter().map(knockout_question).collect();
        let keys = DigestKeys::parse_for_tests("BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=").unwrap();
        let organization = OrganizationId::from_uuid(uuid::Uuid::from_u128(1));
        let revision = keys.form_revision(organization, &questions);
        prop_assert_eq!(&revision, &keys.form_revision(organization, &questions.clone()));
        let other = OrganizationId::from_uuid(uuid::Uuid::from_u128(2));
        prop_assert_ne!(&revision, &keys.form_revision(other, &questions));

        let at = index.index(questions.len());
        let mut reworded = questions.clone();
        reworded[at].question.push('!');
        let mut flipped = questions.clone();
        flipped[at].disqualifying_answer = match flipped[at].disqualifying_answer {
            crate::jobs::DisqualifyingAnswer::Yes => crate::jobs::DisqualifyingAnswer::No,
            crate::jobs::DisqualifyingAnswer::No => crate::jobs::DisqualifyingAnswer::Yes,
        };
        let mut removed = questions.clone();
        removed.remove(at);
        let mut added = questions.clone();
        added.push(questions[at].clone());
        let mut reversed = questions.clone();
        reversed.reverse();
        for changed in [reworded, flipped, removed, added] {
            prop_assert_ne!(&revision, &keys.form_revision(organization, &changed));
        }
        if reversed.iter().zip(&questions).any(|(a, b)| a != b) {
            prop_assert_ne!(&revision, &keys.form_revision(organization, &reversed));
        }
    }
}
