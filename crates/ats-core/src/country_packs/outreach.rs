use super::{CountryCode, CountryPackRegistry, NoticeLocale};

pub struct Pack {
    pub id: &'static str,
    pub basis: &'static str,
    pub citation: &'static str,
    pub email: [&'static str; 2],
    pub sms: [&'static str; 2],
    contact: [&'static str; 2],
    sources: [&'static str; 2],
}

pub const PACKS: [Pack; 4] = [
    Pack {
        id: "br",
        contact: [
            include_str!("br/outreach/contact_attestation.en-US.txt"),
            include_str!("br/outreach/contact_attestation.pt-BR.txt"),
        ],
        sources: [
            include_str!("br/outreach/source_labels.en-US.tsv"),
            include_str!("br/outreach/source_labels.pt-BR.tsv"),
        ],
        citation: "LGPD Art. 7, IX",
        basis: include_str!("br/outreach/lawful_basis.json"),
        email: [
            include_str!("br/outreach/footer_email.en-US.txt"),
            include_str!("br/outreach/footer_email.pt-BR.txt"),
        ],
        sms: [
            include_str!("br/outreach/footer_sms.en-US.txt"),
            include_str!("br/outreach/footer_sms.pt-BR.txt"),
        ],
    },
    Pack {
        id: "eu",
        contact: [
            include_str!("eu/outreach/contact_attestation.en-US.txt"),
            include_str!("eu/outreach/contact_attestation.pt-BR.txt"),
        ],
        sources: [
            include_str!("eu/outreach/source_labels.en-US.tsv"),
            include_str!("eu/outreach/source_labels.pt-BR.tsv"),
        ],
        citation: "GDPR Art. 6(1)(f)",
        basis: include_str!("eu/outreach/lawful_basis.json"),
        email: [
            include_str!("eu/outreach/footer_email.en-US.txt"),
            include_str!("eu/outreach/footer_email.pt-BR.txt"),
        ],
        sms: [
            include_str!("eu/outreach/footer_sms.en-US.txt"),
            include_str!("eu/outreach/footer_sms.pt-BR.txt"),
        ],
    },
    Pack {
        id: "us",
        contact: [
            include_str!("us/outreach/contact_attestation.en-US.txt"),
            include_str!("us/outreach/contact_attestation.pt-BR.txt"),
        ],
        sources: [
            include_str!("us/outreach/source_labels.en-US.tsv"),
            include_str!("us/outreach/source_labels.pt-BR.tsv"),
        ],
        citation: "CAN-SPAM Act",
        basis: include_str!("us/outreach/lawful_basis.json"),
        email: [
            include_str!("us/outreach/footer_email.en-US.txt"),
            include_str!("us/outreach/footer_email.pt-BR.txt"),
        ],
        sms: [
            include_str!("us/outreach/footer_sms.en-US.txt"),
            include_str!("us/outreach/footer_sms.pt-BR.txt"),
        ],
    },
    Pack {
        id: "generic",
        contact: [
            include_str!("generic/outreach/contact_attestation.en-US.txt"),
            include_str!("generic/outreach/contact_attestation.pt-BR.txt"),
        ],
        sources: [
            include_str!("generic/outreach/source_labels.en-US.tsv"),
            include_str!("generic/outreach/source_labels.pt-BR.tsv"),
        ],
        citation: "First contact with opt-out",
        basis: include_str!("generic/outreach/lawful_basis.json"),
        email: [
            include_str!("generic/outreach/footer_email.en-US.txt"),
            include_str!("generic/outreach/footer_email.pt-BR.txt"),
        ],
        sms: [
            include_str!("generic/outreach/footer_sms.en-US.txt"),
            include_str!("generic/outreach/footer_sms.pt-BR.txt"),
        ],
    },
];

pub fn resolve(country: Option<CountryCode>, unit: CountryCode) -> &'static Pack {
    let recipient = country
        .map(CountryPackRegistry::for_country)
        .filter(|pack| pack.id().as_str() != "generic")
        .unwrap_or_else(|| CountryPackRegistry::for_country(unit));
    pack_by_id(recipient.id().as_str())
}

pub fn recipient_pack(country: Option<CountryCode>, job_country: CountryCode) -> &'static Pack {
    let recipient = CountryPackRegistry::for_country(country.unwrap_or(job_country));
    pack_by_id(recipient.id().as_str())
}

fn pack_by_id(id: &str) -> &'static Pack {
    PACKS
        .iter()
        .find(|pack| pack.id == id)
        .expect("outreach pack")
}

impl Pack {
    pub fn source(&self, locale: NoticeLocale, label: Option<&str>) -> &'static str {
        let labels = self.sources[usize::from(locale.as_str() == "pt-BR")];
        let rows = labels.lines().filter_map(|row| row.split_once('\t'));
        let mut fallback = None;
        for (key, value) in rows {
            if Some(key) == label {
                return value;
            }
            if key == "*" {
                fallback = Some(value);
            }
        }
        fallback.expect("outreach source fallback")
    }

    pub fn contact_attestation(&self, locale: NoticeLocale) -> &'static str {
        self.contact[usize::from(locale.as_str() == "pt-BR")].trim_end()
    }

    pub fn footer(&self, locale: NoticeLocale, sms: bool) -> &'static str {
        let index = usize::from(locale.as_str() == "pt-BR");
        if sms {
            self.sms[index]
        } else {
            self.email[index]
        }
    }
}

#[test]
fn outreach_footer_uses_the_recipient_country_and_translates_known_sources() {
    let country = |code: &str| CountryCode::parse(code).unwrap();
    assert_eq!(recipient_pack(None, country("BR")).id, "br");
    assert_eq!(
        recipient_pack(Some(country("GB")), country("BR")).id,
        "generic"
    );
    assert_eq!(recipient_pack(Some(country("US")), country("BR")).id, "us");
    for pack in PACKS {
        for (language, labels) in [("en-US", pack.sources[0]), ("pt-BR", pack.sources[1])] {
            let event = labels
                .lines()
                .find_map(|line| line.strip_prefix("event\t"))
                .unwrap();
            let locale = NoticeLocale::parse(language).unwrap();
            assert_eq!(pack.source(locale, Some("event")), event);
            assert_eq!(pack.source(locale, Some("github")), "GitHub");
            assert_eq!(pack.source(locale, Some("linkedin")), "LinkedIn");
            assert!(!pack.source(locale, None).is_empty());
        }
    }
}

#[test]
fn outreach_footers_always_include_the_notice_and_stop_method() {
    for pack in PACKS {
        for footer in pack.email {
            assert!(footer.contains("{notice_link}") && footer.contains("{opt_out_link}"));
        }
        for footer in pack.sms {
            assert!(footer.contains("{notice_link}") && footer.contains("STOP"));
            assert!(!footer.contains("{opt_out_link}"));
        }
    }
}
