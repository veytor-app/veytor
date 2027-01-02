use super::*;
use question_plan::{Anchor, PlannedQuestion, QuestionPlan};

use ats_core::{
    ai::{AiCallContext, CandidateRequest, LlmGateway},
    candidates::identity::DigestKeys,
    country_packs::{CountryCode, FieldKind},
    ids::InterviewAttemptId,
    jobs::{JobContent, JobLanguage, guardrail::JobGuardrail},
};
use question_plan::{PURPOSE, QuestionPlanOutput};

pub(super) struct Planner {
    gateway: LlmGateway,
    keys: DigestKeys,
}

impl Interviewer {
    pub fn with_planner(mut self, gateway: LlmGateway, keys: DigestKeys) -> Self {
        self.planner = Some(Planner { gateway, keys });
        self
    }

    pub async fn start_official(&self, link: RoomLink) -> Result<Attempt, Error> {
        let mut room = link.lock(&self.pool, None).await?;
        let attempt = room.start_official().await?;
        let Some(planner) = &self.planner else {
            let job = room.job_content().await?;
            let country = room.locale_country().await?;
            let plan = validate(
                Vec::new(),
                &job,
                None,
                country,
                room.locale(),
                attempt.total,
            );
            return persist(room, attempt.id, plan).await;
        };
        let id = InterviewAttemptId::from_uuid(attempt.id);
        let input = room.plan_input(id, &planner.keys).await?;
        let country = room.locale_country().await?;
        if input.inputs.is_empty() {
            let plan = fallback(room.locale(), attempt.total);
            return persist(room, attempt.id, plan).await;
        }
        let locale = room.locale().to_owned();
        room.commit().await?;
        let request = CandidateRequest {
            instructions: format!(
                "Write {} distinct interview questions in {locale} about concrete past situations, tasks, actions and results. Use only the supplied criteria and optional position indices or skill names. Never ask about protected characteristics or use delivery traits.",
                attempt.total
            ),
            inputs: input.inputs,
            image: None,
            schema: question_plan::output_schema(),
            max_output_tokens: 2048,
        };
        let context = AiCallContext {
            organization_id: link.organization_id().as_uuid(),
            purpose: PURPOSE,
            request_id: id.to_string(),
        };
        let completion = planner
            .gateway
            .complete_for_candidate::<QuestionPlanOutput>(
                &context,
                &input.ticket,
                request,
                &input.check,
            )
            .await
            .ok();
        let mut room = link.lock(&self.pool, Some(id)).await?;
        let allowed = room
            .recheck_plan(&input.check, &input.ticket, completion.as_ref())
            .await?;
        let proposals = completion
            .filter(|_| allowed)
            .map(|c| c.value.questions)
            .unwrap_or_default();
        let plan = validate(
            proposals,
            &input.job,
            input.anchors.as_ref(),
            country,
            &locale,
            attempt.total,
        );
        persist(room, attempt.id, plan).await
    }
}

fn validate(
    proposals: Vec<question_plan::QuestionProposal>,
    job: &JobContent,
    anchors: Option<&room::Anchors>,
    country: CountryCode,
    locale: &str,
    total: u16,
) -> QuestionPlan {
    let criteria = &job.requirements.criteria;
    if criteria.is_empty() {
        return fallback(locale, total);
    }
    let total = usize::from(total);
    // Questions are written in the room's language, which may differ from the job's.
    let language = JobLanguage::parse(locale).unwrap_or(job.language);
    let passes = |text: &str, language| {
        JobGuardrail::check_text(text, country, FieldKind::KnockoutQuestion, language).is_empty()
    };
    let mut plan: QuestionPlan = Vec::new();
    for proposal in proposals {
        if plan.len() == total {
            break;
        }
        let text = proposal.text.trim();
        if text.is_empty()
            || text.chars().count() > question_plan::MAX_QUESTION_CHARS
            || plan.iter().any(|q| q.text == text)
            || !criteria.iter().any(|c| c.id == proposal.criterion_id)
            || !passes(text, language)
        {
            continue;
        }
        let valid = match &proposal.anchor {
            Anchor::Position { index } => {
                anchors.is_some_and(|a| a.positions.get(*index as usize).is_some())
            }
            Anchor::Skill { name } => anchors.is_some_and(|a| a.skills.contains(name)),
            Anchor::Criterion {} => true,
        };
        let anchor = if valid {
            proposal.anchor
        } else {
            Anchor::Criterion {}
        };
        plan.push(PlannedQuestion::new(
            text.to_owned(),
            Some(proposal.criterion_id),
            anchor,
        ));
    }
    // One fixed question for each criterion without one. Its name comes from the job,
    // so the text is checked in both languages.
    for criterion in criteria {
        if plan.len() == total {
            break;
        }
        if plan.iter().any(|q| q.criterion_id == Some(criterion.id)) {
            continue;
        }
        let text = ats_core::country_packs::criterion_question(locale, &criterion.name);
        if passes(&text, language)
            && passes(&text, job.language)
            && !plan.iter().any(|q| q.text == text)
        {
            plan.push(PlannedQuestion::new(
                text,
                Some(criterion.id),
                Anchor::Criterion {},
            ));
        }
    }
    // The pack's general questions fill the rest, each used once.
    for (text, criterion) in ats_core::country_packs::star_questions(locale)
        .lines()
        .zip(criteria.iter().cycle())
    {
        if plan.len() == total {
            break;
        }
        if !plan.iter().any(|q| q.text == text) {
            plan.push(PlannedQuestion::new(
                text.to_owned(),
                Some(criterion.id),
                Anchor::Criterion {},
            ));
        }
    }
    plan
}

fn fallback(locale: &str, count: u16) -> QuestionPlan {
    let questions = ats_core::country_packs::star_questions(locale);
    questions
        .lines()
        .take(count.into())
        .map(|text| PlannedQuestion::new(text.to_owned(), None, Anchor::Criterion {}))
        .collect()
}

async fn persist(room: LockedRoom, id: uuid::Uuid, plan: QuestionPlan) -> Result<Attempt, Error> {
    let first = plan.first().ok_or(Error::Unavailable)?;
    let question = Question {
        question_id: first.question_id,
        kind: QuestionKind::Question,
        text: first.text.clone(),
    };
    let plan = serde_json::to_value(plan).map_err(|_| Error::Unavailable)?;
    room.store_plan(
        ats_core::ids::InterviewAttemptId::from_uuid(id),
        plan,
        question,
    )
    .await
}
