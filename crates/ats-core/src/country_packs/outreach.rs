use super::{CountryCode, CountryPackRegistry, NoticeLocale};

pub struct Pack {
    pub id: &'static str,
    pub basis: &'static str,
    pub citation: &'static str,
    pub email: [&'static str; 2],
    pub sms: [&'static str; 2],
}

pub const PACKS: [Pack; 4] = [
    Pack {
        id: "br",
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
    PACKS
        .iter()
        .find(|pack| pack.id == recipient.id().as_str())
        .expect("outreach pack")
}

impl Pack {
    pub fn source(&self, locale: NoticeLocale) -> &'static str {
        if locale.as_str() == "pt-BR" {
            "perfil público"
        } else {
            "public profile"
        }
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
