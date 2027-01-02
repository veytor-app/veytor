//! The task `outreach.template_check` (outreach spec §7.6): after an account write, checks
//! again every template the organization still needs.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use crate::ai::Clock;
use crate::db::DbError;
use crate::ids::{ChannelAccountId, OrganizationId};
use crate::messaging::ChannelKind;
use crate::messaging::accounts::{self, AccountCheck, AccountStatus, Templates};
use crate::messaging::templates::{TemplateReadError, TemplateReader};
use crate::outreach::template;
use crate::repo::messaging_accounts::{self, StoredAccount};
use crate::repo::outreach::template_checks::{self, Check, Input};
use crate::secrets::SecretKeys;
use crate::tenancy::{TenantScope, TenantTx};

/// Why the task is to be run again.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no template reader or secret keys are configured")]
    NotConfigured,
    #[error("the access secret could not be read")]
    Secret,
    #[error(transparent)]
    Provider(#[from] TemplateReadError),
    #[error(transparent)]
    Db(#[from] DbError),
}

#[derive(Clone)]
pub struct TemplateCheck {
    pub pool: PgPool,
    pub clock: Arc<dyn Clock>,
    pub reader: Option<Arc<dyn TemplateReader>>,
    pub secrets: Option<Arc<SecretKeys>>,
    pub lock_timeout: Duration,
}

impl TemplateCheck {
    /// Checks the account of `input`. Writes nothing when it is no longer the active WhatsApp
    /// account, or changed while the provider answered: that write enqueued its own task.
    pub async fn run(&self, input: Input) -> Result<(), Error> {
        let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
        let id = ChannelAccountId::from_uuid(input.account_id);
        let mut tx = TenantTx::begin(&self.pool, &scope).await?;
        let account = active(&mut tx, id).await?;
        let references = template_checks::references(&mut tx).await?;
        tx.commit().await?;
        let Some(account) = account else {
            return Ok(());
        };
        if references.is_empty() {
            return Ok(());
        }
        let (Some(reader), Some(secrets)) = (&self.reader, &self.secrets) else {
            return Err(Error::NotConfigured);
        };
        let access_secret = accounts::decrypt_secret(
            Some(secrets),
            account.organization_id,
            accounts::ACCESS_COLUMN,
            &account.access_secret,
        )
        .map_err(|_| Error::Secret)?;
        let check = AccountCheck {
            kind: account.kind,
            sender_id: account.sender_id.clone(),
            provider_account_id: account.provider_account_id.clone(),
            access_secret,
            templates: Templates::default(),
        };
        let mut definitions = BTreeMap::new();
        for reference in &references {
            if !definitions.contains_key(&reference.template_name) {
                let found = reader.templates(&check, &reference.template_name).await?;
                definitions.insert(reference.template_name.clone(), found);
            }
        }

        let mut tx = TenantTx::begin_guarded(&self.pool, &scope, self.lock_timeout).await?;
        messaging_accounts::lock_channel(&mut tx, ChannelKind::Whatsapp).await?;
        let current = active(&mut tx, id).await?;
        if current.is_none_or(|current| current.updated_at != account.updated_at) {
            return Ok(());
        }
        // The sequences as they are now: one activated meanwhile checked its own templates.
        let mut checks: BTreeMap<(String, String), Check> = BTreeMap::new();
        for reference in template_checks::references(&mut tx).await? {
            let Some(found) = definitions.get(&reference.template_name) else {
                continue;
            };
            let definition = found.iter().find(|d| d.language == reference.language);
            let passed =
                template::compare(found, &reference.language, reference.parameters).is_ok();
            checks
                .entry((reference.template_name.clone(), reference.language.clone()))
                // One matching step passes the template: the claim compares the parameter
                // count with its own step, so the others are still refused.
                .and_modify(|check| check.passed |= passed)
                .or_insert_with(|| Check {
                    template_name: reference.template_name.clone(),
                    language: reference.language.clone(),
                    template_sha256: template::sha256(definition),
                    passed,
                    body_parameters: definition.map(|d| d.body_parameters),
                    fixed_text: definition.map(|d| d.text.clone()),
                });
        }
        let now = self.clock.now();
        for check in checks.values() {
            template_checks::record(&mut tx, id, account.updated_at, check, now).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

async fn active(tx: &mut TenantTx, id: ChannelAccountId) -> Result<Option<StoredAccount>, DbError> {
    Ok(messaging_accounts::get(tx, id).await?.filter(|account| {
        account.kind == ChannelKind::Whatsapp && account.status == AccountStatus::Active
    }))
}
