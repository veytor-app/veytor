//! Consent and privacy spec §9 S1: notice coverage and content (AC 2), notice hashes (AC 3), the
//! `combine` properties (AC 4), and the profile of every country (AC 5).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use proptest::prelude::*;

use super::*;
use crate::country_packs::{CountryCode, CountryPackRegistry};

fn packs() -> Vec<PrivacyProfile> {
    CountryPackRegistry::packs()
        .iter()
        .map(|pack| pack.privacy_profile(pack.countries()[0]))
        .collect()
}

fn profile(code: &str) -> PrivacyProfile {
    CountryPackRegistry::privacy_profile(CountryCode::parse(code).unwrap())
}

fn notices_dir(pack: PackId) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/country_packs")
        .join(pack.as_str())
        .join("notices")
}

fn values(organization: &str) -> NoticeValues {
    NoticeValues {
        organization_name: organization.to_owned(),
        business_unit_name: format!("{organization} Unit"),
        privacy_contact: format!("privacy@{}.example", organization.to_lowercase()),
        retention_days: 180,
        portal_url: format!(
            "https://veytor.example/privacy/{}",
            organization.to_lowercase()
        ),
    }
}

// --- AC 2: every pack has every notice in every locale -------------------------------------

#[test]
fn every_pack_has_every_notice_in_every_locale() {
    let profiles = packs();
    assert_eq!(
        profiles.iter().map(|p| p.pack.as_str()).collect::<Vec<_>>(),
        ["us", "eu", "br", "generic"]
    );
    for profile in &profiles {
        assert_eq!(profile.notices.pack(), profile.pack);
        for kind in NoticeKind::ALL {
            for locale in NoticeLocale::ALL {
                let notice = profile.notices.get(kind, locale);
                assert_eq!(
                    (notice.pack(), notice.kind(), notice.locale()),
                    (profile.pack, kind, locale)
                );
                assert!(notice.version() >= 1);
                assert!(!notice.template().trim().is_empty());
            }
        }
        assert_eq!(profile.notices.iter().count(), 8, "{}", profile.pack);
    }
}

#[test]
fn interview_notices_cover_recordings_and_human_decisions_in_every_pack() {
    for profile in packs() {
        let kind = NoticeKind::Purpose(Purpose::InterviewRecording);
        for (locale, phrases) in [
            (
                NoticeLocale::EnUs,
                [
                    "transcripts",
                    "recordings",
                    "AI draft",
                    "only your words",
                    "face, voice or accent",
                    "A person decides",
                    "deletes",
                ],
            ),
            (
                NoticeLocale::PtBr,
                [
                    "transcrições",
                    "gravações",
                    "rascunho da IA",
                    "apenas suas palavras",
                    "rosto, voz ou sotaque",
                    "Uma pessoa decide",
                    "exclui",
                ],
            ),
        ] {
            let notice = profile.notices.get(kind, locale);
            assert_eq!(notice.version(), 2, "{} {locale}", profile.pack);
            for phrase in phrases {
                assert!(
                    notice.template().contains(phrase),
                    "{} {locale}: {phrase}",
                    profile.pack
                );
            }
        }
    }
}

/// Every file in `notices/` is a notice the pack reads, or the hash list: a notice added on disk
/// but not listed in the pack's `privacy.rs` fails here.
#[test]
fn each_notices_directory_holds_exactly_the_read_files() {
    for profile in packs() {
        let on_disk: BTreeSet<String> = std::fs::read_dir(notices_dir(profile.pack))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        let mut expected: BTreeSet<String> = profile
            .notices
            .iter()
            .map(|n| format!("{}.{}.md", n.kind(), n.locale()))
            .collect();
        expected.insert("hashes.tsv".to_owned());
        assert_eq!(on_disk, expected, "{}", profile.pack);
    }
}

/// One minimal file for every kind and locale.
fn complete_files() -> Vec<(String, String)> {
    NoticeKind::ALL
        .iter()
        .flat_map(|kind| {
            NoticeLocale::ALL.iter().map(move |locale| {
                (
                    format!("{kind}.{locale}.md"),
                    "---\nversion: 1\n---\nText.\n".to_owned(),
                )
            })
        })
        .collect()
}

fn as_refs(files: &[(String, String)]) -> Vec<(&str, &str)> {
    files
        .iter()
        .map(|(f, c)| (f.as_str(), c.as_str()))
        .collect()
}

#[test]
fn a_pack_missing_a_notice_for_any_kind_or_locale_is_refused() {
    let complete = complete_files();
    assert!(Notices::parse(PackId("test"), &as_refs(&complete)).is_ok());
    for missing in 0..complete.len() {
        let mut files = complete.clone();
        let (name, _) = files.remove(missing);
        let error = Notices::parse(PackId("test"), &as_refs(&files)).unwrap_err();
        assert!(
            matches!(error, NoticeError::Missing { .. }),
            "{name}: {error}"
        );
        assert_eq!(error.to_string(), format!("{name} is missing"));
    }
}

#[test]
fn malformed_notice_files_are_refused() {
    let parse = |file: &str, contents: &str| {
        let mut files: Vec<(String, String)> = complete_files()
            .into_iter()
            .filter(|(name, _)| name != file)
            .collect();
        files.push((file.to_owned(), contents.to_owned()));
        Notices::parse(PackId("test"), &as_refs(&files))
    };
    let file = "privacy.en-US.md";
    for header in [
        "version: 1\nText.\n",
        "---\nversion: 0\n---\nText.\n",
        "---\nversion: 01\n---\nText.\n",
        "---\nversion: -1\n---\nText.\n",
        "---\nversion:1\n---\nText.\n",
        "---\nversion: 1\nText.\n",
        "---\nversion: 1\n--\nText.\n",
    ] {
        assert!(
            matches!(parse(file, header), Err(NoticeError::Header { .. })),
            "{header:?}"
        );
    }
    assert!(matches!(
        parse(file, "---\nversion: 1\n---\n \n"),
        Err(NoticeError::Empty { .. })
    ));
    for template in [
        "Hello {organisation_name}.",
        "Hello {organization_name.",
        "Hello organization_name}.",
        "Hello {}.",
        "Hello { organization_name }.",
    ] {
        let contents = format!("---\nversion: 1\n---\n{template}\n");
        assert!(
            matches!(parse(file, &contents), Err(NoticeError::Placeholder { .. })),
            "{template:?}"
        );
    }
    assert!(matches!(
        parse("privacy.pt-BR.md", "---\nversion: 2\n---\nTexto.\n"),
        Err(NoticeError::VersionMismatch {
            kind: NoticeKind::Privacy
        })
    ));
    for name in [
        "privacy.en-us.md",
        "privacy.md",
        "consent.en-US.md",
        "privacy.en-US.txt",
    ] {
        assert!(
            matches!(
                parse(name, "---\nversion: 1\n---\nText.\n"),
                Err(NoticeError::FileName { .. })
            ),
            "{name}"
        );
    }
    let duplicate = Notices::parse(
        PackId("test"),
        &[
            ("privacy.en-US.md", "---\nversion: 1\n---\nA.\n"),
            ("privacy.en-US.md", "---\nversion: 1\n---\nB.\n"),
        ],
    );
    assert!(matches!(duplicate, Err(NoticeError::Duplicate { .. })));
}

/// The template keeps what follows the header byte for byte (besides line endings), and its
/// version comes from the header.
#[test]
fn the_header_is_not_part_of_the_template() {
    let files: Vec<(String, String)> = NoticeKind::ALL
        .iter()
        .flat_map(|kind| {
            NoticeLocale::ALL.iter().map(move |locale| {
                (
                    format!("{kind}.{locale}.md"),
                    format!("---\nversion: 7\n---\n# {kind}\n\nBody for {{organization_name}}.\n"),
                )
            })
        })
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(f, c)| (f.as_str(), c.as_str()))
        .collect();
    let notices = Notices::parse(PackId("test"), &refs).unwrap();
    let notice = notices.get(NoticeKind::Privacy, NoticeLocale::PtBr);
    assert_eq!(notice.version(), 7);
    assert_eq!(notices.version(NoticeKind::Privacy), 7);
    assert_eq!(
        notice.template(),
        "# privacy\n\nBody for {organization_name}.\n"
    );
}

// --- AC 2: what the notices say ----------------------------------------------------------------

fn assert_mentions(pack: &str, kinds: &[NoticeKind], phrases: &[(NoticeLocale, &[&str])]) {
    let profile = packs()
        .into_iter()
        .find(|p| p.pack.as_str() == pack)
        .unwrap();
    for kind in kinds {
        for (locale, phrases) in phrases {
            let template = profile.notices.get(*kind, *locale).template();
            for phrase in *phrases {
                assert!(
                    template.contains(phrase),
                    "{pack} {kind} {locale} lacks {phrase:?}"
                );
            }
        }
    }
}

#[test]
fn eu_notices_name_the_ai_act_high_risk_class_and_the_right_to_human_review_and_explanation() {
    assert_mentions(
        "eu",
        &[
            NoticeKind::Privacy,
            NoticeKind::Purpose(Purpose::AiScoring),
            NoticeKind::Purpose(Purpose::InterviewRecording),
        ],
        &[
            (
                NoticeLocale::EnUs,
                &["AI Act", "high-risk", "human review", "explanation"],
            ),
            (
                NoticeLocale::PtBr,
                &["AI Act", "alto risco", "revisão humana", "explicação"],
            ),
        ],
    );
}

#[test]
fn br_notices_name_the_lgpd_review_right() {
    assert_mentions(
        "br",
        &[
            NoticeKind::Privacy,
            NoticeKind::Purpose(Purpose::AiScoring),
            NoticeKind::Purpose(Purpose::InterviewRecording),
        ],
        &[
            (NoticeLocale::EnUs, &["LGPD", "art. 20", "review"]),
            (NoticeLocale::PtBr, &["LGPD", "art. 20", "revisão"]),
        ],
    );
}

#[test]
fn us_notices_name_the_one_year_record_hold() {
    assert_mentions(
        "us",
        &[
            NoticeKind::Privacy,
            NoticeKind::Purpose(Purpose::TalentPool),
        ],
        &[
            (NoticeLocale::EnUs, &["one year", "applicant records"]),
            (NoticeLocale::PtBr, &["um ano", "registros de candidatos"]),
        ],
    );
}

#[test]
fn rendering_fills_every_placeholder() {
    for profile in packs() {
        for notice in profile.notices.iter() {
            let rendered = notice.render(&values("Acme"));
            assert!(!rendered.contains(['{', '}']), "{}", notice.kind());
            assert!(
                rendered.contains("Acme"),
                "{} {}",
                profile.pack,
                notice.kind()
            );
        }
    }
}

// --- AC 3: notice hashes ---------------------------------------------------------------------

/// The hashes each pack pins in `notices/hashes.tsv`. Changing a notice is a new version (spec
/// §6.2): a changed text with an unchanged version fails here, and so does any change to the
/// hashing.
#[test]
fn notice_hashes_match_the_pinned_list() {
    for profile in packs() {
        let path = notices_dir(profile.pack).join("hashes.tsv");
        let pinned: BTreeMap<(String, String), (u32, String)> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let columns: Vec<&str> = line.split('\t').collect();
                let [kind, locale, version, sha256] = columns[..] else {
                    panic!("{}: malformed line {line:?}", path.display());
                };
                (
                    (kind.to_owned(), locale.to_owned()),
                    (version.parse().unwrap(), sha256.to_owned()),
                )
            })
            .collect();
        let actual: BTreeMap<(String, String), (u32, String)> = profile
            .notices
            .iter()
            .map(|n| {
                (
                    (n.kind().to_string(), n.locale().to_string()),
                    (n.version(), n.sha256_hex()),
                )
            })
            .collect();
        assert_eq!(
            actual, pinned,
            "{}: a notice changed. Give it a new version and update hashes.tsv.",
            profile.pack
        );
    }
}

#[test]
fn the_hash_is_the_sha256_of_the_template_and_ignores_the_organization() {
    for profile in packs() {
        for notice in profile.notices.iter() {
            assert_eq!(notice.sha256(), notice_sha256(notice.template()));
            assert_eq!(notice.sha256_hex().len(), 64);
            // Two organizations see different texts under one identity.
            let acme = notice.render(&values("Acme"));
            let globex = notice.render(&values("Globex"));
            assert_ne!(acme, globex, "{} {}", profile.pack, notice.kind());
            assert_ne!(notice_sha256(&acme), notice.sha256());
        }
    }
}

#[test]
fn a_known_template_has_a_known_hash() {
    // `printf 'Hello {organization_name}.\n' | sha256sum`
    assert_eq!(
        hex::encode(notice_sha256("Hello {organization_name}.\n")),
        "0d2b976bd799de499ff71255d117dc1aa67cf4b5239e83020fdc12c5217516b9"
    );
}

#[test]
fn line_endings_do_not_change_the_hash() {
    for profile in packs() {
        for notice in profile.notices.iter() {
            let crlf = notice.template().replace('\n', "\r\n");
            assert_eq!(notice_sha256(&crlf), notice.sha256());
        }
    }
}

fn all_notices() -> Vec<Notice> {
    packs()
        .into_iter()
        .flat_map(|p| p.notices.iter().cloned().collect::<Vec<_>>())
        .collect()
}

proptest! {
    /// AC 3: changing any one character of any notice changes its hash.
    #[test]
    fn changing_one_character_changes_the_hash(
        index in any::<prop::sample::Index>(),
        position in any::<prop::sample::Index>(),
        replacement in any::<char>(),
    ) {
        let notices = all_notices();
        let notice = index.get(&notices);
        let chars: Vec<char> = notice.template().chars().collect();
        let at = position.index(chars.len());
        // Line endings are normalized by design, so a `\r` placed before a `\n` is not a change.
        prop_assume!(replacement != chars[at] && replacement != '\r');
        let mut changed = chars.clone();
        changed[at] = replacement;
        let changed: String = changed.into_iter().collect();
        prop_assert_ne!(notice_sha256(&changed), notice.sha256());
    }
}

// --- AC 4: combine ----------------------------------------------------------------------------

fn notices_strategy() -> impl Strategy<Value = &'static Notices> {
    prop::sample::select(
        packs()
            .into_iter()
            .map(|p| p.notices)
            .collect::<Vec<&'static Notices>>(),
    )
}

prop_compose! {
    fn retention_strategy()(a in 0u32..2000, b in 0u32..2000, c in 0u32..2000) -> RetentionRule {
        let mut days = [a, b, c];
        days.sort_unstable();
        RetentionRule::new(days[1], days[0], days[2]).unwrap()
    }
}

prop_compose! {
    fn profile_strategy()(
        notices in notices_strategy(),
        export in 0u32..120,
        erasure in 0u32..120,
        review in 0u32..120,
        retention in retention_strategy(),
        legal_hold_days in 0u32..2000,
        talent_pool_validity_months in 0u32..60,
        versions in prop::collection::vec(1u32..5, 3),
    ) -> PrivacyProfile {
        PrivacyProfile {
            pack: notices.pack(),
            notices,
            response_days: RightsDeadlines { export, erasure, review },
            retention,
            legal_hold_days,
            talent_pool_validity_months,
            min_valid_notice_version: Purpose::ALL.into_iter().zip(versions).collect(),
        }
    }
}

/// What follows the notices: the controller's pack, its notices, and its minimum valid notice
/// versions. `combine` takes them from the business unit's profile, so they are the one
/// non-commutative part.
fn without_notices(profile: &PrivacyProfile) -> PrivacyProfile {
    let reference = packs().remove(0);
    PrivacyProfile {
        pack: reference.pack,
        notices: reference.notices,
        min_valid_notice_version: BTreeMap::new(),
        ..profile.clone()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    #[test]
    fn combine_is_idempotent(a in profile_strategy(), b in profile_strategy()) {
        prop_assert_eq!(PrivacyProfile::combine(&a, &a), a.clone());
        // Combining the result with either input again changes nothing.
        let ab = PrivacyProfile::combine(&a, &b);
        prop_assert_eq!(PrivacyProfile::combine(&ab, &b), ab.clone());
        prop_assert_eq!(PrivacyProfile::combine(&ab, &a), ab.clone());
        prop_assert_eq!(PrivacyProfile::combine(&ab, &ab), ab);
    }

    #[test]
    fn combine_is_commutative_except_for_notices(a in profile_strategy(), b in profile_strategy()) {
        let ab = PrivacyProfile::combine(&a, &b);
        let ba = PrivacyProfile::combine(&b, &a);
        prop_assert_eq!(without_notices(&ab), without_notices(&ba));
        // The notices are the business unit's (the controller's).
        prop_assert_eq!(ab.pack, a.pack);
        prop_assert!(std::ptr::eq(ab.notices, a.notices));
        prop_assert_eq!(&ab.min_valid_notice_version, &a.min_valid_notice_version);
        prop_assert_eq!(ba.pack, b.pack);
        prop_assert!(std::ptr::eq(ba.notices, b.notices));
    }

    #[test]
    fn combine_is_never_weaker_than_either_input(a in profile_strategy(), b in profile_strategy()) {
        let c = PrivacyProfile::combine(&a, &b);
        for input in [&a, &b] {
            prop_assert!(c.response_days.export <= input.response_days.export);
            prop_assert!(c.response_days.erasure <= input.response_days.erasure);
            prop_assert!(c.response_days.review <= input.response_days.review);
            prop_assert!(c.legal_hold_days >= input.legal_hold_days);
            prop_assert!(c.talent_pool_validity_months <= input.talent_pool_validity_months);
            prop_assert!(c.retention.min_days() >= input.retention.min_days());
            // The max is the smaller max, unless that is below the combined min.
            prop_assert!(
                c.retention.max_days() <= input.retention.max_days()
                    || c.retention.max_days() == c.retention.min_days()
            );
        }
        // Each combined value is one of the inputs' values, never a new one.
        prop_assert!([a.legal_hold_days, b.legal_hold_days].contains(&c.legal_hold_days));
        prop_assert_eq!(
            c.retention.min_days(),
            a.retention.min_days().max(b.retention.min_days())
        );
        prop_assert_eq!(
            c.retention.max_days(),
            a.retention.max_days().min(b.retention.max_days()).max(c.retention.min_days())
        );
    }

    #[test]
    fn the_combined_default_lies_inside_the_combined_bounds(
        a in profile_strategy(),
        b in profile_strategy(),
    ) {
        let c = PrivacyProfile::combine(&a, &b);
        prop_assert!(c.retention.min_days() <= c.retention.default_days());
        prop_assert!(c.retention.default_days() <= c.retention.max_days());
        prop_assert_eq!(
            Some(c.retention),
            RetentionRule::new(
                c.retention.default_days(),
                c.retention.min_days(),
                c.retention.max_days()
            )
        );
        prop_assert_eq!(
            c.retention.default_days(),
            c.retention.clamp(a.retention.default_days().min(b.retention.default_days()))
        );
    }
}

#[test]
fn combine_follows_the_spec_example_of_a_us_unit_and_an_eu_candidate() {
    let us = profile("US");
    let de = profile("DE");
    let c = PrivacyProfile::combine(&us, &de);
    assert_eq!(c.pack.as_str(), "us");
    assert_eq!(
        c.response_days,
        RightsDeadlines {
            export: 30,
            erasure: 30,
            review: 30
        }
    );
    // min 365 (us), max min(1095, 730) = 730, default min(365, 180) clamped to 365.
    assert_eq!(RetentionRule::new(365, 365, 730), Some(c.retention));
    assert_eq!(c.legal_hold_days, 365);
    assert_eq!(c.talent_pool_validity_months, 24);
    let c = PrivacyProfile::combine(&profile("BR"), &us);
    assert_eq!(c.pack.as_str(), "br");
    assert_eq!(c.response_days.export, 15);
    assert_eq!(RetentionRule::new(365, 365, 730), Some(c.retention));
}

#[test]
fn retention_rules_must_hold_their_default_inside_their_bounds() {
    assert!(RetentionRule::new(180, 30, 730).is_some());
    assert!(RetentionRule::new(30, 30, 30).is_some());
    assert!(RetentionRule::new(29, 30, 730).is_none());
    assert!(RetentionRule::new(731, 30, 730).is_none());
    assert!(RetentionRule::new(100, 200, 50).is_none());
}

// --- AC 5: every country has exactly one profile, with the spec §6.2 values -------------------

#[test]
fn every_assigned_code_resolves_to_its_pack_profile() {
    let mut count = 0;
    for code in CountryCode::all() {
        let pack = CountryPackRegistry::for_country(code);
        let profile = CountryPackRegistry::privacy_profile(code);
        assert_eq!(profile.pack, pack.id(), "{code}");
        assert_eq!(profile.notices.pack(), pack.id(), "{code}");
        // Every other pack does not cover the code, so this profile is the only one.
        assert_eq!(
            CountryPackRegistry::packs()
                .iter()
                .filter(|p| p.countries().contains(&code))
                .count(),
            1,
            "{code}"
        );
        count += 1;
    }
    assert_eq!(count, 249);
}

fn assert_values(
    code: &str,
    pack: &str,
    days: u32,
    retention: (u32, u32, u32),
    legal_hold_days: u32,
) {
    let profile = profile(code);
    assert_eq!(profile.pack.as_str(), pack, "{code}");
    assert_eq!(
        profile.response_days,
        RightsDeadlines {
            export: days,
            erasure: days,
            review: days
        },
        "{code}"
    );
    assert_eq!(
        Some(profile.retention),
        RetentionRule::new(retention.0, retention.1, retention.2),
        "{code}"
    );
    assert_eq!(profile.legal_hold_days, legal_hold_days, "{code}");
    assert_eq!(profile.talent_pool_validity_months, 24, "{code}");
}

#[test]
fn profiles_hold_the_spec_values() {
    assert_values("DE", "eu", 30, (180, 30, 730), 0);
    assert_values("BR", "br", 15, (180, 30, 730), 0);
    assert_values("US", "us", 45, (365, 365, 1095), 365);
    assert_values("JP", "generic", 30, (180, 30, 730), 0);
    assert_values("GB", "generic", 30, (180, 30, 730), 0);
}

#[test]
fn minimum_valid_notice_versions_cover_every_purpose_and_exist() {
    for profile in packs() {
        assert_eq!(
            profile
                .min_valid_notice_version
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            Purpose::ALL,
            "{}",
            profile.pack
        );
        for (purpose, min) in &profile.min_valid_notice_version {
            assert!(*min >= 1);
            assert!(
                *min <= profile.notices.version(NoticeKind::Purpose(*purpose)),
                "{} {purpose}",
                profile.pack
            );
        }
    }
}

#[test]
fn purposes_and_locales_round_trip_their_ids() {
    for purpose in Purpose::ALL {
        assert_eq!(Purpose::parse(purpose.as_str()), Some(purpose));
    }
    assert_eq!(
        Purpose::ALL.map(Purpose::as_str),
        ["ai_scoring", "interview_recording", "talent_pool"]
    );
    assert_eq!(Purpose::parse("privacy"), None);
    for locale in NoticeLocale::ALL {
        assert_eq!(NoticeLocale::parse(locale.as_str()), Some(locale));
    }
    assert_eq!(NoticeLocale::parse("pt-br"), None);
}

#[test]
fn a_neutral_notice_states_no_retention_period_in_any_pack_or_locale() {
    // A value no template could contain by chance.
    let mut filled = values("Acme");
    filled.retention_days = 987_654;
    for profile in packs() {
        for notice in profile.notices.iter() {
            let neutral = notice.render_neutral(&filled);
            assert!(
                !neutral.contains("987654"),
                "{:?} {:?}: {neutral}",
                notice.pack(),
                notice.kind()
            );
            assert!(!neutral.contains('{'), "an unfilled placeholder");
            // Only the retention lines changed, and the template's hash is untouched.
            let plain = notice.render(&filled);
            let changed = plain
                .lines()
                .zip(neutral.lines())
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(
                changed,
                notice
                    .template()
                    .lines()
                    .filter(|line| line.contains("{retention_days}"))
                    .count()
            );
        }
    }
}

#[test]
fn a_neutral_notice_points_to_the_privacy_contact_in_every_locale() {
    let filled = values("Acme");
    for profile in packs() {
        for notice in profile.notices.iter() {
            let neutral = notice.render_neutral(&filled);
            assert!(
                neutral.contains("privacy@acme.example"),
                "{:?} {:?}: {neutral}",
                notice.pack(),
                notice.kind()
            );
        }
    }
}

#[test]
fn a_neutral_notice_without_a_contact_names_the_organization_only() {
    let mut filled = values("Acme");
    filled.privacy_contact = String::new();
    for profile in packs() {
        for notice in profile.notices.iter() {
            let neutral = notice.render_neutral(&filled);
            assert!(
                neutral.contains("Acme"),
                "{:?} {:?}: {neutral}",
                notice.pack(),
                notice.kind()
            );
            // No empty address: no dangling preposition, no double space or empty punctuation.
            for marker in ["contact .", "fale com .", "contact  ", "fale com  "] {
                assert!(!neutral.contains(marker), "{marker:?}: {neutral}");
            }
            // The ordinary render still points to the portal.
            let plain = notice.render(&filled);
            assert!(plain.contains("https://veytor.example/privacy/acme"));
        }
    }
}

/// The talent pool notices state the months in fixed words, and a grant under them expires by the
/// shorter pack of unit and candidate country: while that holds, every pack and every notice
/// must say the same number.
#[test]
fn every_talent_pool_notice_states_the_months_of_every_pack() {
    const SPEC: &str = "see docs/specs/consent-privacy-and-ai-audit.md section 6.3: before a \
                        pack goes below 24 months, the notice must state the months that apply";
    let months = profile("US").talent_pool_validity_months;
    for code in CountryCode::all() {
        let profile = profile(code.as_str());
        assert_eq!(
            profile.talent_pool_validity_months, months,
            "{code}; {SPEC}"
        );
        for (locale, unit) in [
            (NoticeLocale::EnUs, "months"),
            (NoticeLocale::PtBr, "meses"),
        ] {
            let notice = profile
                .notices
                .get(NoticeKind::Purpose(Purpose::TalentPool), locale);
            let words: Vec<&str> = notice.template().split_whitespace().collect();
            let stated: Vec<&str> = words
                .windows(2)
                .filter(|pair| pair[1].trim_end_matches([',', '.']) == unit)
                .map(|pair| pair[0])
                .collect();
            assert_eq!(stated, [months.to_string()], "{code} {unit}; {SPEC}");
        }
    }
    assert_eq!(
        NoticeLocale::ALL.len(),
        2,
        "add the new locale here; {SPEC}"
    );
}
