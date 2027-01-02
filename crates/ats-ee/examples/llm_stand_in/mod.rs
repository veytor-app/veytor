//! The fake AI provider of the Enterprise E2E server, for the organizations that ask for it.
//! An organization asks with a file named `llm-<organization id>` in the server's phone
//! directory. Every other organization resolves as on any server.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ats_api::app::{ApiConfig, PreparedApi, StartupError, served_fake};
use ats_core::ai::{
    BoxFuture, CredentialResolver, EmbeddingSupport, EndpointSource, LlmError, ProviderConfig,
    ProviderKind,
};
use ats_core::tenancy::TenantTx;
use ats_ee::interviewer::{next_step, question_plan};
use uuid::Uuid;

struct MarkedFake {
    directory: PathBuf,
    stored: Arc<dyn CredentialResolver>,
}

impl MarkedFake {
    /// Read at each call: the organizations are created after the server starts.
    fn is_marked(&self, organization: Uuid) -> bool {
        self.directory.join(format!("llm-{organization}")).is_file()
    }
}

impl CredentialResolver for MarkedFake {
    fn resolve(
        &self,
        organization_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        if !self.is_marked(organization_id) {
            return self.stored.resolve(organization_id);
        }
        Box::pin(async {
            Ok(Some(ProviderConfig {
                provider: ProviderKind::Fake,
                base_url: None,
                endpoint_source: EndpointSource::Operator,
                model: "fake-model".into(),
                api_key: Default::default(),
                embedding_model: None,
                account_generation: None,
            }))
        })
    }

    fn embedding_support<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        lock: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        if !self.is_marked(tx.organization_id().as_uuid()) {
            return self.stored.embedding_support(tx, lock);
        }
        Box::pin(async { Ok(EmbeddingSupport::Unsupported) })
    }
}

/// Gives the organizations marked in `directory` the fake provider. The fixtures of the
/// Enterprise journeys are registered on `fake` here: Community code cannot import them.
pub fn install(
    api: PreparedApi,
    config: &ApiConfig,
    directory: &Path,
) -> Result<PreparedApi, StartupError> {
    let fake = served_fake();
    question_plan::register_fixtures(&fake);
    next_step::register_fixtures(&fake);
    let directory = directory.to_owned();
    api.with_llm_stand_in(config, Arc::new(fake), |stored| {
        Arc::new(MarkedFake { directory, stored })
    })
}
