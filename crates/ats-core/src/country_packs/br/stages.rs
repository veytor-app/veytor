//! The `pt-BR` labels of the pipeline's default stages.

/// The label of the default stage `key`, as `frontend/src/locales/pt-BR.json` shows it.
pub(crate) fn default_stage_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "applied" => "Inscrição",
        "screening" => "Triagem",
        "interview" => "Entrevista",
        "offer" => "Proposta",
        "hired" => "Contratação",
        "rejected" => "Reprovação",
        _ => return None,
    })
}
