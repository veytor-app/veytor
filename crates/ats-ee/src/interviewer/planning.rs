use super::*;
use question_plan::{Anchor, PlannedQuestion, QuestionPlan};

impl Interviewer {
    pub async fn start_official(&self, link: RoomLink) -> Result<Attempt, Error> {
        let mut room = link.lock(&self.pool, None).await?;
        let attempt = room.start_official().await?;
        let plan = fallback(room.locale(), attempt.total);
        persist(room, attempt.id, plan).await
    }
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
