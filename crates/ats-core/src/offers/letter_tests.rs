use proptest::prelude::*;

use super::*;

#[derive(Deserialize)]
struct Vector {
    country: String,
    city: String,
    subdivision: Option<String>,
    workplace: String,
    currency: String,
    contract_type: String,
    canonical: String,
    sha256: String,
}

macro_rules! vectors {
    ($($pack:literal),*) => {
        [$(
            (include_str!(concat!("../country_packs/", $pack, "/offers/vector.en-US.json")), JobLanguage::EnUs),
            (include_str!(concat!("../country_packs/", $pack, "/offers/vector.pt-BR.json")), JobLanguage::PtBr),
        )*]
    };
}

const SET: [&str; 2] = ["sign_on_bonus", "additional_terms"];

fn render_vector(vector: &Vector, language: JobLanguage) -> (String, Terms) {
    let country = CountryCode::parse(&vector.country).unwrap();
    let currency = Currency::parse(&vector.currency).unwrap();
    let label = contract_label(country, &vector.contract_type, language).unwrap();
    let extra = "Equity: \"100\" units.\nBadge {A}.".to_owned();
    let values = BTreeMap::from([
        ("candidate_name", "Ada Example".to_owned()),
        ("job_title", "Backend Engineer".to_owned()),
        ("organization_name", "Example Group".to_owned()),
        ("business_unit_name", "Example Unit".to_owned()),
        ("contract_type", label.clone()),
        (
            "work_location",
            format_location(
                country,
                vector.subdivision.as_deref(),
                Some(&vector.city),
                WorkplaceType::parse(&vector.workplace).unwrap(),
                language,
            ),
        ),
        (
            "start_date",
            format_date("2027-01-05".parse().unwrap(), language),
        ),
        (
            "base_salary",
            format_pay(12_000_000, currency, SalaryPeriod::Year, language),
        ),
        ("sign_on_bonus", format_money(500_000, currency, language)),
        ("additional_terms", extra.clone()),
    ]);
    let letter = render(&default_letter(country, language, &SET), &values).unwrap();
    let terms = Terms {
        additional_terms: extra,
        base_salary_cents: 12_000_000,
        contract_type: vector.contract_type.clone(),
        contract_type_label: label,
        currency: vector.currency.clone(),
        salary_period: "year".to_owned(),
        sign_on_bonus_cents: Some(500_000),
        start_date: "2027-01-05".to_owned(),
        variable_pay_target_cents: None,
    };
    (letter, terms)
}

#[test]
fn every_pack_and_language_matches_its_committed_vector() {
    for (file, language) in vectors!("us", "eu", "br", "generic") {
        let vector: Vector = serde_json::from_str(file).unwrap();
        let (letter, terms) = render_vector(&vector, language);
        assert_eq!(
            String::from_utf8(canonical_snapshot(&letter, &terms)).unwrap(),
            vector.canonical
        );
        assert_eq!(hex::encode(snapshot_sha256(&letter, &terms)), vector.sha256);
    }
}

#[test]
fn a_change_of_any_term_changes_the_digest_of_the_same_letter() {
    let (file, language) = vectors!("us")[0];
    let vector: Vector = serde_json::from_str(file).unwrap();
    let (letter, terms) = render_vector(&vector, language);
    let digest = snapshot_sha256(&letter, &terms);
    let changes: [fn(&mut Terms); 9] = [
        |t| t.additional_terms.push('.'),
        |t| t.base_salary_cents += 1,
        |t| t.contract_type.push('x'),
        |t| t.contract_type_label.push('x'),
        |t| t.currency.push('x'),
        |t| t.salary_period.push('x'),
        |t| t.sign_on_bonus_cents = Some(500_001),
        |t| t.start_date.push('x'),
        |t| t.variable_pay_target_cents = Some(1),
    ];
    for change in changes {
        let mut changed = terms.clone();
        change(&mut changed);
        assert_ne!(snapshot_sha256(&letter, &changed), digest);
    }
}

#[test]
fn braces_are_placeholders_escapes_or_unknown() {
    assert!(placeholders_are_known("{{literal}} {base_salary} }}"));
    for body in ["{salary}", "{", "}", "{base_salary", "{ base_salary }"] {
        assert!(!placeholders_are_known(body), "{body}");
    }
    assert!(!shows("{{base_salary}}", "base_salary"));
    let values = BTreeMap::from([("candidate_name", "{base_salary}".to_owned())]);
    assert_eq!(
        render("{{a}} {candidate_name}", &values).unwrap(),
        "{a} {base_salary}"
    );
    assert_eq!(
        render("{sign_on_bonus} {sign_on_bonus}", &values),
        Err(vec!["sign_on_bonus"])
    );
}

#[test]
fn a_default_letter_shows_exactly_the_terms_the_offer_sets() {
    for country in ["US", "DE", "BR", "JP"] {
        for language in [JobLanguage::EnUs, JobLanguage::PtBr] {
            let country = CountryCode::parse(country).unwrap();
            for set in [
                vec![],
                vec!["sign_on_bonus", "variable_pay_target", "additional_terms"],
            ] {
                let body = default_letter(country, language, &set);
                assert!(placeholders_are_known(&body));
                assert!(shows(&body, "base_salary") && shows(&body, "start_date"));
                for term in ["sign_on_bonus", "variable_pay_target", "additional_terms"] {
                    assert_eq!(shows(&body, term), set.contains(&term), "{term}");
                }
                assert!(!body.contains("\n\n\n"));
            }
        }
    }
}

proptest! {
    #[test]
    fn rendering_never_panics_and_accepts_what_it_calls_known(body in "[a-z{}_ \u{e9}]{0,40}") {
        let known = placeholders_are_known(&body);
        let values: BTreeMap<&str, String> =
            PLACEHOLDERS.into_iter().map(|name| (name, String::new())).collect();
        let rendered = render(&body, &values);
        prop_assert!(rendered.is_ok() || !known);
    }
}
