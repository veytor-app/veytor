//! The committed answers of the fake to interview turns (ADR 0026 A7). A clip that a browser
//! recorded holds no text, so the job title picks a script with `[[interview-script:<name>]]`.

const MARKER: &str = "[[interview-script:";

/// The answers of one official attempt, in order.
type Attempt = &'static [&'static str];

const SCRIPTS: &[(&str, &[Attempt])] =
    &[("interview-room-journey", &[FIRST_ATTEMPT, SECOND_ATTEMPT])];

/// The answer of the script that `job_title` names, for the `answer`-th answer of `attempt`,
/// both from 1.
pub(super) fn answer(job_title: &str, attempt: u16, answer: u16) -> Option<&'static str> {
    let (name, _) = job_title.split_once(MARKER)?.1.split_once("]]")?;
    let (_, attempts) = SCRIPTS.iter().find(|(script, _)| *script == name)?;
    let answers = attempts.get(usize::from(attempt).checked_sub(1)?)?;
    answers.get(usize::from(answer).checked_sub(1)?).copied()
}

/// Five planned questions, each with its follow-up.
const FIRST_ATTEMPT: Attempt = &[
    "At Northwind, our nightly billing export started to miss its deadline, and finance could \
     not close the month. I was the engineer on call and took ownership of it.",
    "The result was that the export went from six hours to forty minutes, after I profiled the \
     queries and replaced a loop of single reads with one batched join.",
    "Two teams wanted opposite changes to the same public API. I wrote both proposals on one \
     page and asked each team for the failure it was most afraid of.",
    "We kept the old field for two releases and added the new one beside it. Both teams \
     shipped on time and no customer integration broke.",
    "I released a migration that locked the orders table for three minutes. I stopped the \
     rollout, told support what customers would see, and wrote the timeline that same day.",
    "Afterwards I added a lock timeout to every migration and a check in the pipeline. We have \
     not had a blocking migration since then.",
    "A new colleague was struggling with code review. We paired twice a week, and I asked them \
     to explain each change before I said anything about it.",
    "After two months they were reviewing payment changes on their own, and they later led the \
     move to the new invoicing service.",
    "We had to choose between building a queue and using the database we already ran. I \
     measured our peak load, which was two hundred jobs a minute.",
    "We stayed on the database. It took one week instead of a quarter, and I wrote down the \
     load at which we should decide again.",
];

/// The same five questions on a second attempt.
const SECOND_ATTEMPT: Attempt = &[
    "In my second year at Northwind, search results became stale for up to a day. I was asked \
     to find out why and to fix it before a large customer launch.",
    "I replaced the daily rebuild with updates driven by each change, and results were then \
     current within ten seconds, two weeks before the launch.",
    "A product manager and I disagreed about cutting audit logging to meet a date. I listed \
     which customer contracts required it and what each option would cost.",
    "We shipped on the date with audit logging and moved a reporting screen to the next \
     release. The product manager agreed that it was the better cut.",
    "I once deleted a feature flag that a partner still depended on. I restored it within \
     fifteen minutes and called the partner myself.",
    "Since then every flag has a named owner and a removal date, and we check the traffic \
     before we delete one.",
    "Our team had no shared way to handle incidents. I drafted a one page guide and ran two \
     practice sessions with everyone who was on call.",
    "The median time to restore service fell from fifty minutes to eighteen over the \
     following quarter.",
    "We had to decide whether to split our service in two. I mapped which changes had crossed \
     both parts during the last six months.",
    "Most changes touched both, so we kept one service and drew a module boundary inside it. \
     Deploys stayed simple and reviews became smaller.",
];
