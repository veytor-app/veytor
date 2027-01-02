//! The turn loop (interviews spec §§6.5 and 7.6): an answer clip is checked, claimed,
//! transcribed, given its next step and committed. The provider calls run between two
//! transactions, bounded by the turn timeout.
use super::*;
use ats_core::{
    ai::{
        AiCallContext, AudioInput, AudioMediaType, AudioSubject, CandidateCompletion,
        CandidateRequest, Label, Transcript,
    },
    country_packs::NoticeLocale,
    ids::InterviewAttemptId,
    interviews::room::{Claimed, TurnClaim, TurnInput},
};
use next_step::NextStepOutput;
use std::{collections::HashMap, sync::Mutex, time::Duration};

const CLIP_MAX_BYTES: u64 = 8 * 1024 * 1024;
const CLIP_MAX_MS: u32 = 3 * 60 * 1000;
/// Turns that one process serves at once, and how many of them one organization may hold.
const PROCESS_TURNS: usize = 16;
const ORGANIZATION_TURNS: usize = 4;
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// A turn holds its request for up to the turn timeout, so there is no queue (ADR 0026 A6).
#[derive(Default)]
pub(super) struct Capacity(Mutex<HashMap<OrganizationId, usize>>);

impl Capacity {
    fn admit(&self, org: OrganizationId) -> Result<Slot<'_>, Error> {
        let mut held = self.0.lock().map_err(|_| Error::Unavailable)?;
        if held.values().sum::<usize>() >= PROCESS_TURNS
            || held.get(&org).copied().unwrap_or_default() >= ORGANIZATION_TURNS
        {
            return Err(Error::RetryableUnavailable(RETRY_AFTER));
        }
        *held.entry(org).or_default() += 1;
        Ok(Slot(self, org))
    }
}

struct Slot<'a>(&'a Capacity, OrganizationId);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if let Ok(mut held) = self.0.0.lock()
            && let Some(count) = held.get_mut(&self.1)
        {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.1);
            }
        }
    }
}

/// What the provider calls of one turn returned.
struct Heard {
    transcript: CandidateCompletion<Transcript>,
    next: Option<CandidateCompletion<NextStepOutput>>,
}

impl Interviewer {
    pub(super) async fn answer(
        &self,
        link: RoomLink,
        attempt: InterviewAttemptId,
        clip: AnswerClip,
    ) -> Result<Answer, Error> {
        let seconds = check_clip(&clip).await?;
        let planner = self.planner.as_ref().ok_or(Error::Unavailable)?;
        let org = link.organization_id();
        let _slot = self.capacity.admit(org)?;
        let input = TurnInput {
            client_turn_id: clip.client_turn_id,
            question_id: clip.question_id,
            start_ms: clip.start_ms,
            end_ms: clip.end_ms,
        };
        let claim = match link
            .lock(&self.pool, Some(attempt))
            .await?
            .claim_turn(attempt, input, clip.received_at, self.turn_timeout)
            .await?
        {
            Claimed::Stored(answer) => return Ok(*answer),
            Claimed::New(claim) => claim,
        };
        let calls = self.call_providers(planner, link, attempt, &claim, clip.audio, seconds);
        let heard = match tokio::time::timeout(self.turn_timeout, calls).await {
            Ok(Ok(heard)) => heard,
            Ok(Err(_)) | Err(_) => {
                // The release says why instead, when the room no longer takes the turn.
                link.lock(&self.pool, Some(attempt))
                    .await?
                    .release_turn(&claim)
                    .await?;
                return Err(Error::RetryableUnavailable(RETRY_AFTER));
            }
        };
        let locale = NoticeLocale::parse(&claim.locale).ok_or(Error::Unavailable)?;
        let follow_up = heard
            .next
            .as_ref()
            .and_then(|next| next_step::select(&next.value, locale));
        link.lock(&self.pool, Some(attempt))
            .await?
            .commit_turn(
                &claim,
                &heard.transcript,
                heard
                    .next
                    .as_ref()
                    .map(|next| (next, next_step::PROMPT_VERSION)),
                follow_up,
            )
            .await
    }

    async fn call_providers(
        &self,
        planner: &planning::Planner,
        link: RoomLink,
        attempt: InterviewAttemptId,
        claim: &TurnClaim,
        audio: Upload,
        seconds: u32,
    ) -> Result<Heard, Error> {
        let context = |purpose| AiCallContext {
            organization_id: link.organization_id().as_uuid(),
            purpose,
            request_id: claim.turn_id().to_string(),
        };
        let transcript = planner
            .gateway
            .transcribe_for_candidate(
                &context("interviews.turn_transcription"),
                &claim.ticket,
                AudioInput {
                    organization_id: link.organization_id(),
                    candidate_id: link.candidate_id(),
                    bytes: audio.bytes.into(),
                    media_type: AudioMediaType::Webm,
                    seconds,
                    language_hint: Some(claim.locale.clone()),
                    subject: AudioSubject::InterviewTurn {
                        job_title: claim.job_title.clone(),
                        attempt: claim.attempt_number,
                        answer: claim.answer_number,
                    },
                },
                &claim.check,
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        let heard = transcript.value.text.trim();
        let follow_up_open = matches!(claim.mode, AttemptMode::Official) && !claim.follow_up_asked;
        if !follow_up_open || heard.is_empty() {
            return Ok(Heard {
                transcript,
                next: None,
            });
        }
        let label = |name| Label::new(name).map_err(|_| Error::Unavailable);
        let mut room = link.lock(&self.pool, Some(attempt)).await?;
        let inputs = room.turn_inputs(
            claim,
            [
                (label(next_step::QUESTION_LABEL)?, claim.question.clone()),
                (label(next_step::ANSWER_LABEL)?, heard.to_owned()),
            ],
        )?;
        room.commit().await?;
        let locale = NoticeLocale::parse(&claim.locale).ok_or(Error::Unavailable)?;
        let next = planner
            .gateway
            .complete_for_candidate::<NextStepOutput>(
                &context(next_step::PURPOSE),
                &claim.ticket,
                CandidateRequest {
                    instructions: next_step::instructions(locale),
                    inputs,
                    image: None,
                    schema: next_step::output_schema(),
                    max_output_tokens: 256,
                },
                &claim.check,
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(Heard {
            transcript,
            next: Some(next),
        })
    }
}

/// Refuses a bad clip before any provider call, and returns its duration in seconds.
async fn check_clip(clip: &AnswerClip) -> Result<u32, Error> {
    let length = clip
        .end_ms
        .checked_sub(clip.start_ms)
        .filter(|length| (1..=CLIP_MAX_MS).contains(length))
        .ok_or(Error::InvalidMedia("media.invalid_offsets"))?;
    if clip.audio.bytes.len() as u64 > CLIP_MAX_BYTES {
        return Err(Error::TooLarge);
    }
    let _checked = attempt_recording::check_audio(
        &clip.audio.content_type,
        Box::pin(futures_util::stream::iter([Ok(clip.audio.bytes.clone())])),
        CLIP_MAX_BYTES,
    )
    .await?;
    Ok(length.div_ceil(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_organization_holds_four_turns_and_a_process_sixteen() {
        let capacity = Capacity::default();
        let organizations: Vec<_> = (0..5).map(|_| OrganizationId::new()).collect();
        let mut held = Vec::new();
        for org in &organizations[..4] {
            for _ in 0..ORGANIZATION_TURNS {
                held.push(capacity.admit(*org).unwrap());
            }
            assert!(matches!(
                capacity.admit(*org),
                Err(Error::RetryableUnavailable(RETRY_AFTER))
            ));
        }
        assert!(capacity.admit(organizations[4]).is_err());
        held.pop();
        assert!(capacity.admit(organizations[4]).is_ok());
    }
}
