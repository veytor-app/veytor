//! The fixed stage-entry producer and recovery operations in protected mode, and the
//! equivalent legacy recovery query for the existing Underway Job adapter.

use std::future::Future;
use std::pin::Pin;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    AssessmentFinalization, AssessmentInvitation, AssessmentQueue, OrdinaryQueue, StageEntryInput,
    StageEntryQueue, StageEntryRecovery,
};
use crate::db::DbError;

/// Why a stage-entry task is enqueued. The purpose is part of the signed proof, so a proof for
/// one operation never authorizes another, and recovery is distinguishable from ordinary work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageEntryPurpose {
    Create,
    Release,
    Move,
    Recovery,
}

impl StageEntryPurpose {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Release => "release",
            Self::Move => "move",
            Self::Recovery => "recovery",
        }
    }
}

/// The separately provisioned stage-entry producer capability. Its MAC key is held by the
/// trusted application process, never by serving SQL; the database stores only the verifier.
/// Only [`Self::authorize`] is public, and it signs only the canonical identity it is given in
/// the caller's live transaction.
pub struct StageEntryProducer {
    installation_id: Uuid,
    generation: Uuid,
    key: [u8; 32],
}

impl std::fmt::Debug for StageEntryProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StageEntryProducer")
            .field("installation_id", &self.installation_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl StageEntryProducer {
    pub const fn new(installation_id: Uuid, generation: Uuid, key: [u8; 32]) -> Self {
        Self {
            installation_id,
            generation,
            key,
        }
    }

    /// Records one single-use permit for the canonical identity in this live transaction. The
    /// trusted domain operation calls it only after it authorized the principal and checked the
    /// canonical business row, and then enqueues on the same connection.
    pub async fn authorize(
        &self,
        connection: &mut PgConnection,
        input: StageEntryInput,
        purpose: StageEntryPurpose,
    ) -> Result<(), DbError> {
        self.authorize_all(connection, &[input], purpose).await
    }

    /// [`Self::authorize`] for several transitions: two statements for any number.
    pub async fn authorize_all(
        &self,
        connection: &mut PgConnection,
        inputs: &[StageEntryInput],
        purpose: StageEntryPurpose,
    ) -> Result<(), DbError> {
        let (transaction, login): (String, String) =
            sqlx::query_as("SELECT pg_current_xact_id()::text, session_user::text")
                .fetch_one(&mut *connection)
                .await?;
        let organizations: Vec<_> = inputs.iter().map(|i| i.organization_id).collect();
        let transitions: Vec<_> = inputs.iter().map(|i| i.transition_id).collect();
        let proofs: Vec<_> = inputs
            .iter()
            .map(|input| self.proof(&login, *input, purpose, &transaction).to_vec())
            .collect();
        sqlx::query(
            "SELECT queue_runtime.authorize_stage_entry(i.organization, i.transition, $3, $4, i.proof)
             FROM unnest($1::uuid[], $2::uuid[], $5::bytea[]) AS i(organization, transition, proof)",
        )
        .bind(organizations)
        .bind(transitions)
        .bind(purpose.as_str())
        .bind(self.generation)
        .bind(proofs)
        .execute(connection)
        .await?;
        Ok(())
    }

    fn proof(
        &self,
        login: &str,
        input: StageEntryInput,
        purpose: StageEntryPurpose,
        transaction: &str,
    ) -> [u8; 32] {
        let installation = self.installation_id.to_string();
        let generation = self.generation.to_string();
        let organization = input.organization_id.to_string();
        let transition = input.transition_id.to_string();
        let fields = [
            "veytor.queue.stage-entry.v1",
            installation.as_str(),
            generation.as_str(),
            login,
            organization.as_str(),
            super::STAGE_ENTRY_QUEUE,
            transition.as_str(),
            purpose.as_str(),
            transaction,
        ];
        sign_fields(&self.key, &fields)
    }
}

fn sign_fields(key: &[u8; 32], fields: &[&str]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    for field in fields {
        mac.update(&(field.len() as u32).to_be_bytes());
        mac.update(field.as_bytes());
    }
    mac.finalize().into_bytes().into()
}

/// Trusted producer for the originating assessment transaction. The MAC is consumed
/// by the fixed enqueue statement itself, so no authorization survives that statement.
#[derive(Debug)]
pub struct ProtectedAssessmentQueue(StageEntryProducer);

impl ProtectedAssessmentQueue {
    pub const fn new(installation_id: Uuid, generation: Uuid, key: [u8; 32]) -> Self {
        Self(StageEntryProducer::new(installation_id, generation, key))
    }

    async fn proof(
        &self,
        connection: &mut PgConnection,
        organization: Uuid,
        queue: OrdinaryQueue,
        submission: Uuid,
        arguments: &[&str],
    ) -> Result<[u8; 32], DbError> {
        let (transaction, login): (String, String) =
            sqlx::query_as("SELECT pg_current_xact_id()::text, session_user::text")
                .fetch_one(connection)
                .await?;
        let installation = self.0.installation_id.to_string();
        let generation = self.0.generation.to_string();
        let organization = organization.to_string();
        let submission = submission.to_string();
        let mut fields = vec![
            "veytor.queue.assessments.v1",
            &installation,
            &generation,
            &login,
            &organization,
            queue.name(),
            &submission,
        ];
        fields.extend_from_slice(arguments);
        fields.push(&transaction);
        Ok(sign_fields(&self.0.key, &fields))
    }

    pub fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        job: AssessmentInvitation,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(
                sqlx::query_scalar(
                    "SELECT queue_runtime.assessment_recovery_eligible($1,$2,$3,$4)",
                )
                .bind(job.organization_id)
                .bind(job.submission_id)
                .bind(job.signing_generation)
                .bind(job.link_version)
                .fetch_one(connection)
                .await?,
            )
        })
    }

    /// Reschedule before acknowledging the current job. The database samples its
    /// own clock and ensures at least one second beyond both it and the cutoff.
    pub async fn defer_finalization(
        &self,
        connection: &mut PgConnection,
        input: AssessmentFinalization,
        cutoff: jiff::Timestamp,
    ) -> Result<(), DbError> {
        self.enqueue_finalization(connection, input, cutoff, true)
            .await
    }

    async fn enqueue_finalization(
        &self,
        connection: &mut PgConnection,
        input: AssessmentFinalization,
        cutoff: jiff::Timestamp,
        deferred: bool,
    ) -> Result<(), DbError> {
        let micros = cutoff.as_microsecond();
        let proof = self
            .proof(
                connection,
                input.organization_id,
                OrdinaryQueue::AssessmentFinalize,
                input.submission_id,
                &[&micros.to_string(), &deferred.to_string()],
            )
            .await?;
        sqlx::query("SELECT queue_runtime.enqueue_assessment_finalization($1,$2,$3,$4,$5,$6)")
            .bind(input.organization_id)
            .bind(input.submission_id)
            .bind(micros)
            .bind(deferred)
            .bind(self.0.generation)
            .bind(proof.as_slice())
            .execute(connection)
            .await?;
        Ok(())
    }
}

impl AssessmentQueue for ProtectedAssessmentQueue {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentInvitation,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        ProtectedAssessmentQueue::recovery_eligible(self, connection, input)
    }

    fn invite<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentInvitation,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            let proof = self
                .proof(
                    connection,
                    input.organization_id,
                    OrdinaryQueue::AssessmentInvitation,
                    input.submission_id,
                    &[
                        &input.signing_generation.to_string(),
                        &input.link_version.to_string(),
                    ],
                )
                .await?;
            sqlx::query("SELECT queue_runtime.enqueue_assessment_invitation($1,$2,$3,$4,$5,$6)")
                .bind(input.organization_id)
                .bind(input.submission_id)
                .bind(input.signing_generation)
                .bind(input.link_version)
                .bind(self.0.generation)
                .bind(proof.as_slice())
                .execute(connection)
                .await?;
            Ok(())
        })
    }

    fn finalize<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentFinalization,
        cutoff: jiff::Timestamp,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(self.enqueue_finalization(connection, input, cutoff, false))
    }
}

/// Protected producers must have obtained the appropriate typed permit from their trusted
/// tenant operation before enqueue. The adapter does not mint authorization.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProtectedStageEntryQueue;

impl StageEntryQueue for ProtectedStageEntryQueue {
    fn enqueue_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [StageEntryInput],
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            let organizations: Vec<_> = inputs.iter().map(|i| i.organization_id).collect();
            let transitions: Vec<_> = inputs.iter().map(|i| i.transition_id).collect();
            sqlx::query(
                "SELECT queue_runtime.enqueue_stage_entry(i.organization, i.transition)
                 FROM unnest($1::uuid[], $2::uuid[]) AS i(organization, transition)",
            )
            .bind(organizations)
            .bind(transitions)
            .execute(connection)
            .await?;
            Ok(())
        })
    }

    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            sqlx::query("SELECT queue_runtime.enqueue_stage_entry($1, $2)")
                .bind(input.organization_id)
                .bind(input.transition_id)
                .execute(connection)
                .await?;
            Ok(())
        })
    }
}

impl StageEntryRecovery for ProtectedStageEntryQueue {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(
                sqlx::query_scalar("SELECT queue_runtime.stage_entry_recovery_eligible($1, $2)")
                    .bind(input.organization_id)
                    .bind(input.transition_id)
                    .fetch_one(connection)
                    .await?,
            )
        })
    }
}

/// Recovery query for the single-role Underway layout. Protected startup must select
/// [`ProtectedStageEntryQueue`] instead.
#[derive(Debug, Clone, Copy, Default)]
pub struct LegacyStageEntryRecovery;

impl StageEntryRecovery for LegacyStageEntryRecovery {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM underway.task t
                 WHERE t.task_queue_name = 'pipeline.stage_entry'
                 AND t.input -> 'step_input' = jsonb_build_object('organization_id', $1::uuid, 'transition_id', $2::uuid)
                 AND (t.state = 'pending' OR (t.state = 'in_progress'
                      AND t.last_heartbeat_at IS NOT NULL
                      AND (t.last_heartbeat_at + t.heartbeat > clock_timestamp()
                           OR (SELECT count(*) FROM underway.task_attempt a
                               WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
                               < (t.retry_policy).max_attempts))))",
            )
            .bind(input.organization_id)
            .bind(input.transition_id)
            .fetch_one(connection)
            .await?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Pinned vector of the `veytor.queue.stage-entry.v1` encoding, produced independently by
    // the documented field order and 4-byte big-endian length prefixes over HMAC-SHA256.
    #[test]
    fn proof_matches_the_pinned_encoding_vector() {
        let producer = StageEntryProducer::new(
            Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap(),
            Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap(),
            std::array::from_fn(|index| index as u8),
        );
        let input = StageEntryInput {
            organization_id: Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap(),
            transition_id: Uuid::parse_str("44444444-4444-4444-8444-444444444444").unwrap(),
        };
        assert_eq!(
            hex::encode(producer.proof("queue_producer", input, StageEntryPurpose::Move, "987654")),
            "d4b98ec5da86408c3ef79bfdd76d85826d26aebfdc10a19d17bb70274d1ff43b"
        );
    }
}
