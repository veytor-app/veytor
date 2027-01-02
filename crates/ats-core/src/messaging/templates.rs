//! Reading a provider's approved templates (outreach spec §7.6).

use serde::{Deserialize, Serialize};

use crate::ai::BoxFuture;
use crate::messaging::accounts::AccountCheck;

/// A button of a template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateButton {
    pub quick_reply: bool,
    pub text: String,
}

/// The text of a template that is the same for every recipient. The body keeps its numbered
/// parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateText {
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub footer: Option<String>,
    #[serde(default)]
    pub buttons: Vec<TemplateButton>,
}

impl TemplateText {
    /// Every text a recipient reads: header, body, footer, and buttons.
    pub fn parts(&self) -> impl Iterator<Item = &str> {
        self.header
            .iter()
            .chain([&self.body])
            .chain(&self.footer)
            .map(String::as_str)
            .chain(self.buttons.iter().map(|button| button.text.as_str()))
    }
}

/// One language of a template as the provider holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateDefinition {
    /// The provider's status, `APPROVED` for one it sends.
    pub status: String,
    pub language: String,
    pub body_parameters: u16,
    pub text: TemplateText,
}

/// Why the templates could not be read. It carries nothing of the provider's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TemplateReadError {
    #[error("the provider did not answer")]
    Unreachable,
    #[error("the provider refused the account")]
    Refused,
}

/// Reads every language of the template `name` of an account. Called outside any database
/// transaction.
pub trait TemplateReader: Send + Sync {
    fn templates<'a>(
        &'a self,
        account: &'a AccountCheck,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TemplateDefinition>, TemplateReadError>>;
}
