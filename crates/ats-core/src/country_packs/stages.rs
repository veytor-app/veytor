//! The labels of the pipeline's default stages, for server-side text that names a stage in the
//! reader's language. A default stage stores only its key (pipeline and scorecards spec §3).

use super::{NoticeLocale, br};

/// The label of the default stage `key` in `locale`, or `None` when `key` is no default stage.
pub(crate) fn default_stage_label(locale: NoticeLocale, key: &str) -> Option<&'static str> {
    match locale {
        NoticeLocale::EnUs => Some(match key {
            "applied" => "Applied",
            "screening" => "Screening",
            "interview" => "Interview",
            "offer" => "Offer",
            "hired" => "Hired",
            "rejected" => "Rejected",
            _ => return None,
        }),
        NoticeLocale::PtBr => br::stages::default_stage_label(key),
    }
}

/// What a stage is called in `locale`: a stage someone named keeps its name, and a default stage
/// takes the label of its key.
pub(crate) fn stage_label(
    locale: NoticeLocale,
    name: Option<String>,
    key: Option<String>,
) -> Option<String> {
    name.or_else(|| key.map(|key| default_stage_label(locale, &key).map_or(key, str::to_owned)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server and the app call a default stage the same.
    #[test]
    fn the_labels_are_those_of_the_locale_bundles() {
        for (locale, bundle) in [
            (
                NoticeLocale::EnUs,
                include_str!("../../../../frontend/src/locales/en-US.json"),
            ),
            (
                NoticeLocale::PtBr,
                include_str!("../../../../frontend/src/locales/pt-BR.json"),
            ),
        ] {
            let bundle: serde_json::Value = serde_json::from_str(bundle).expect("a JSON bundle");
            let stages = bundle["pipeline"]["stages"]
                .as_object()
                .expect("the default stages");
            for (key, label) in stages {
                assert_eq!(
                    default_stage_label(locale, key),
                    label.as_str(),
                    "{key} in {}",
                    locale.as_str()
                );
            }
        }
    }
}
