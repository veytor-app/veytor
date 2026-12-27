//! The e-signature disclosure a candidate agrees to (offers spec §6.4). Its identity is the pack,
//! the version, the locale, and the SHA-256 of its text. A published version is immutable and
//! stays in its pack, so a signed disclosure can always be read back.

use sha2::{Digest as _, Sha256};

use super::{CountryPackRegistry, NoticeLocale, PackId};

/// One published text, shown and hashed byte for byte.
#[derive(Debug, PartialEq, Eq)]
pub struct Disclosure {
    pub version: u32,
    pub locale: NoticeLocale,
    pub text: &'static str,
}

impl Disclosure {
    /// The SHA-256 of the text, in hex.
    pub fn sha256_hex(&self) -> String {
        hex::encode(Sha256::digest(self.text.as_bytes()))
    }
}

/// The texts of one version of a pack, `en-US` and `pt-BR`.
macro_rules! disclosure_version {
    ($version:literal, $en:literal, $pt:literal) => {
        [
            $crate::country_packs::Disclosure {
                version: $version,
                locale: $crate::country_packs::NoticeLocale::EnUs,
                text: include_str!($en),
            },
            $crate::country_packs::Disclosure {
                version: $version,
                locale: $crate::country_packs::NoticeLocale::PtBr,
                text: include_str!($pt),
            },
        ]
    };
}
pub(crate) use disclosure_version;

fn published(pack: PackId) -> &'static [Disclosure] {
    CountryPackRegistry::packs()
        .iter()
        .find(|candidate| candidate.id() == pack)
        .map_or(&[], |pack| pack.offer_disclosures())
}

/// The text of `version` of `pack` in `locale`, if it was published.
pub fn disclosure(pack: PackId, version: u32, locale: NoticeLocale) -> Option<&'static Disclosure> {
    of_version(published(pack), version, locale)
}

fn of_version(texts: &[Disclosure], version: u32, locale: NoticeLocale) -> Option<&Disclosure> {
    texts
        .iter()
        .find(|text| text.version == version && text.locale == locale)
}

/// The current version of `pack`, its highest one, in `locale`.
pub fn current_disclosure(pack: PackId, locale: NoticeLocale) -> Option<&'static Disclosure> {
    newest(published(pack), locale)
}

fn newest(texts: &[Disclosure], locale: NoticeLocale) -> Option<&Disclosure> {
    texts
        .iter()
        .filter(|text| text.locale == locale)
        .max_by_key(|text| text.version)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;

    type Listed = BTreeMap<(u32, String), String>;

    fn locked(offers: &Path) -> Listed {
        std::fs::read_to_string(offers.join("esign_disclosure.lock"))
            .expect("every pack has a lock file")
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let columns: Vec<&str> = line.split('\t').collect();
                let [version, locale, sha256] = columns[..] else {
                    panic!("{}: malformed line {line:?}", offers.display());
                };
                (
                    (version.parse().expect("a version"), locale.to_owned()),
                    sha256.to_owned(),
                )
            })
            .collect()
    }

    fn files(offers: &Path) -> Listed {
        std::fs::read_dir(offers)
            .expect("the offers directory")
            .filter_map(|entry| {
                let path = entry.expect("an entry").path();
                let name = path.file_name()?.to_str()?;
                let (version, locale) = name
                    .strip_prefix("esign_disclosure.")?
                    .strip_suffix(".txt")?
                    .split_once('.')?;
                let text = std::fs::read(&path).expect("a text");
                Some((
                    (version.parse().expect("a version"), locale.to_owned()),
                    hex::encode(Sha256::digest(text)),
                ))
            })
            .collect()
    }

    #[test]
    fn a_newer_version_is_current_and_leaves_the_signed_one_readable() {
        let locale = NoticeLocale::EnUs;
        let text = |version, text| Disclosure {
            version,
            locale,
            text,
        };
        let pack = [text(2, "second"), text(1, "first")];
        assert_eq!(newest(&pack, locale), Some(&pack[0]));
        assert_eq!(of_version(&pack, 1, locale), Some(&pack[1]));
    }

    #[test]
    fn every_published_text_is_locked_and_served() {
        for pack in CountryPackRegistry::packs() {
            let id = pack.id();
            let offers = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/country_packs")
                .join(id.to_string())
                .join("offers");
            let locked = locked(&offers);
            assert_eq!(
                files(&offers),
                locked,
                "{id}: a published disclosure changed or went, or a text has no line. New wording \
                 is a new version."
            );
            let served: Listed = published(id)
                .iter()
                .map(|text| {
                    (
                        (text.version, text.locale.as_str().to_owned()),
                        text.sha256_hex(),
                    )
                })
                .collect();
            assert_eq!(served, locked, "{id}: a locked text is not served");
            for locale in NoticeLocale::ALL {
                let current = current_disclosure(id, locale).expect("a current text");
                assert_eq!(current.locale, locale);
                assert_eq!(disclosure(id, current.version, locale), Some(current));
                assert!(!current.text.contains(['{', '}']), "{id}: no placeholders");
                assert_eq!(disclosure(id, current.version + 1, locale), None);
            }
        }
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_text_digest_is_fixed() {
        let disclosure = Disclosure {
            version: 1,
            locale: NoticeLocale::EnUs,
            text: "I agree.",
        };
        assert_eq!(
            disclosure.sha256_hex(),
            "826ff0dab649a97ffdd7779a332accafb35cc161012253a19383db19289d6e02"
        );
    }
}
