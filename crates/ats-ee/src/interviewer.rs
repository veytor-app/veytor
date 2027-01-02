//! Enterprise AI interviewer (ADR 0026 A5): the question plan contracts, and the invitation and
//! access service. The final room slice installs the service.

pub mod attempt_recording;
pub mod next_step;
mod planning;
pub mod question_plan;
mod turns;

pub use ats_core::interviews::room::{
    AttemptDeadline, EXPIRE_SWEEP_JOB, Finish, LockedRoom, RoomKey, RoomLink, attempt_deadline,
    authenticate, expire, expire_sweep,
};
use ats_core::{
    ai::{Clock, gateway::CONTROL_CHARACTER},
    auth::sessions::StaffPrincipal,
    country_packs::messaging::fill,
    email::{EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail, SentEmail},
    extensions::{
        interviewer::*,
        license::{EnterpriseFeature, LicenseGate},
    },
    ids::{BusinessUnitId, InterviewAttemptId, OrganizationId},
    interviews::room::{self, Mail},
    storage::{BoxFuture, ObjectStore},
};
use serde::{Deserialize, Deserializer, de::Error as _};
use sqlx::PgPool;
use std::{fmt, sync::Arc, time::Duration};

/// The default of `INTERVIEW_TURN_TIMEOUT_SECONDS`.
const TURN_TIMEOUT: Duration = Duration::from_secs(60);

/// Decodes a model-written text a person reads: not blank, and with no control character
/// (PostgreSQL refuses a NUL in `jsonb`). The schema does not say this with a `pattern`, which
/// some provider grammar backends refuse or misread. Neither error holds the text.
pub(crate) fn visible_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    if text.chars().any(char::is_control) {
        return Err(D::Error::custom(CONTROL_CHARACTER));
    }
    if text.trim().is_empty() {
        return Err(D::Error::custom("a blank text"));
    }
    Ok(text)
}

/// What the Enterprise binaries compose. It refuses everything, as Community does, until the
/// server activates it with its resources.
#[derive(Debug)]
pub struct Installer {
    license: Arc<dyn LicenseGate>,
}

impl Installer {
    pub fn new(license: Arc<dyn LicenseGate>) -> Self {
        Self { license }
    }
}

impl AiInterviewer for Installer {
    fn activate(&self, runtime: InterviewerRuntime) -> Option<Arc<dyn AiInterviewer>> {
        // An invitation that cannot reach its candidate answers 503 before anything is written.
        let reachable = runtime.email.is_some() && runtime.public_origin.is_some();
        if runtime.link_key.is_none() || !reachable {
            tracing::warn!(
                "no interview invitation can be sent: set {}, EMAIL_BACKEND and PUBLIC_ORIGIN",
                ats_core::interviews::room::KEY_VARIABLE
            );
        }
        let mut interviewer = Interviewer::new(
            runtime.pool,
            self.license.clone(),
            runtime.link_key.filter(|_| reachable),
            runtime.email.unwrap_or_else(|| Arc::new(NoEmail)),
            runtime.public_origin.unwrap_or_default(),
            runtime.clock,
        )
        .with_turn_timeout(runtime.turn_timeout);
        if let Some(gateway) = runtime.gateway {
            interviewer = interviewer.with_planner(gateway, runtime.digest_keys);
        }
        if let Some(store) = runtime.store {
            interviewer = interviewer.with_recordings(store);
        }
        Some(Arc::new(interviewer))
    }

    fn available(&self) -> bool {
        CommunityInterviewer.available()
    }

    fn staff<'a>(
        &'a self,
        principal: &'a StaffPrincipal,
        unit: BusinessUnitId,
        operation: StaffOperation,
    ) -> BoxFuture<'a, Result<StaffResult, Error>> {
        Box::pin(async move { CommunityInterviewer.staff(principal, unit, operation).await })
    }

    fn room<'a>(
        &'a self,
        link: RoomLink,
        operation: RoomOperation,
    ) -> BoxFuture<'a, Result<RoomResult, Error>> {
        Box::pin(async move { CommunityInterviewer.room(link, operation).await })
    }
}

/// The sender of a server without `EMAIL_BACKEND`.
struct NoEmail;

impl EmailSender for NoEmail {
    fn send(&self, _: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async { Err(EmailError::Unavailable) })
    }
}

pub struct Interviewer {
    pool: PgPool,
    license: Arc<dyn LicenseGate>,
    key: Option<RoomKey>,
    sender: Arc<dyn EmailSender>,
    origin: String,
    clock: Arc<dyn Clock>,
    planner: Option<planning::Planner>,
    recordings: Option<Arc<dyn ObjectStore>>,
    turn_timeout: Duration,
    capacity: turns::Capacity,
}

impl fmt::Debug for Interviewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Interviewer")
    }
}

impl Interviewer {
    pub fn new(
        pool: PgPool,
        license: Arc<dyn LicenseGate>,
        key: Option<RoomKey>,
        sender: Arc<dyn EmailSender>,
        origin: String,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            pool,
            license,
            key,
            sender,
            origin,
            clock,
            planner: None,
            recordings: None,
            turn_timeout: TURN_TIMEOUT,
            capacity: turns::Capacity::default(),
        }
    }

    /// Where the recording of a whole attempt is stored.
    pub fn with_recordings(mut self, store: Arc<dyn ObjectStore>) -> Self {
        self.recordings = Some(store);
        self
    }

    /// How long one answer may wait for its provider calls, and how long its claim holds.
    pub fn with_turn_timeout(mut self, timeout: Duration) -> Self {
        self.turn_timeout = timeout;
        self
    }

    async fn record(
        &self,
        link: RoomLink,
        attempt: InterviewAttemptId,
        upload: RecordingUpload,
    ) -> Result<(), Error> {
        let store = self.recordings.as_ref().ok_or(Error::Unavailable)?;
        let room = link.lock(&self.pool, Some(attempt)).await?;
        let Some(pending) = room.reserve_attempt_recording(attempt).await? else {
            return Ok(());
        };
        let file = attempt_recording::store(store.as_ref(), pending.key(), upload).await?;
        let attached = match link.lock(&self.pool, Some(attempt)).await {
            Ok(room) => room.attach_attempt_recording(&pending, &file).await,
            Err(error) => Err(error),
        };
        if attached.is_err() {
            room::discard_upload(&self.pool, link, &pending).await?;
        }
        attached
    }

    pub fn licensed(&self, org: OrganizationId) -> Result<(), Error> {
        if self
            .license
            .status(org, self.clock.now())
            .allows(EnterpriseFeature::Base)
        {
            Ok(())
        } else {
            Err(Error::Disabled)
        }
    }

    /// The final S3 worker retries delivery errors using the persisted notice input.
    pub async fn deliver_opt_out(&self, input: room::OptOutNotice) -> Result<(), Error> {
        let org = OrganizationId::from_uuid(input.organization_id);
        input.deliver(&self.pool, |mail| self.send(org, mail)).await
    }

    async fn send(&self, org: OrganizationId, mail: Mail) -> Result<(), Error> {
        let origin = self.origin.trim_end_matches('/');
        // The opt-out notice goes to the inviter, so it links to the application.
        let link = if mail.opt_out {
            format!(
                "{origin}/jobs/{}/pipeline?application={}",
                mail.job, mail.application
            )
        } else {
            let key = self.key.as_ref().ok_or(Error::Unavailable)?;
            format!(
                "{origin}/interview-room/open#token={}",
                key.token(org, mail.interview, mail.version)
            )
        };
        let expiry = mail.expires_at.strftime("%Y-%m-%d %H:%M UTC").to_string();
        let (subject, body) = mail
            .template
            .split_once("\n---\n")
            .ok_or(Error::Unavailable)?;
        let values = [
            ("organization", mail.organization.as_str()),
            ("job", mail.title.as_str()),
            ("expiry", expiry.as_str()),
            ("link", link.as_str()),
        ];
        let subject = fill(subject.trim(), &values);
        let body = fill(body, &values);
        let key = if mail.opt_out {
            format!("interview.{}.opt-out", mail.interview)
        } else {
            format!("interview.{}.{}", mail.interview, mail.version)
        };
        let id = IdempotencyKey::new(&key).map_err(|_| Error::Unavailable)?;
        let recipient = Mailbox::new(&mail.recipient).map_err(|_| Error::Unavailable)?;
        let email = OutboundEmail::new(vec![recipient], &subject, body, id)
            .map_err(|_| Error::Unavailable)?;
        self.sender
            .send(email)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(())
    }
}

impl AiInterviewer for Interviewer {
    fn available(&self) -> bool {
        true
    }

    fn staff<'a>(
        &'a self,
        principal: &'a StaffPrincipal,
        unit: BusinessUnitId,
        operation: StaffOperation,
    ) -> BoxFuture<'a, Result<StaffResult, Error>> {
        Box::pin(async move {
            let org = principal.organization_id();
            let user = principal.user_id();
            if let StaffOperation::Attempts(id) = operation {
                return Ok(StaffResult::Attempts(
                    room::history(&self.pool, org, unit, user, id).await?,
                ));
            }
            self.licensed(org)?;
            if !matches!(operation, StaffOperation::Cancel(_)) && self.key.is_none() {
                return Err(Error::Unavailable);
            }
            let (metadata, mail) = match operation {
                StaffOperation::Invite(app, input) => {
                    let (metadata, mail) =
                        room::invite(&self.pool, org, unit, user, app, input).await?;
                    (metadata, Some(mail))
                }
                StaffOperation::Resend(id) => {
                    room::manage(&self.pool, org, unit, user, id, true).await?
                }
                StaffOperation::Cancel(id) => {
                    room::manage(&self.pool, org, unit, user, id, false).await?
                }
                StaffOperation::Attempts(_) => unreachable!(),
            };
            if let Some(mail) = mail {
                self.send(org, mail).await?;
            }
            Ok(StaffResult::Interview(Box::new(metadata)))
        })
    }

    fn room<'a>(
        &'a self,
        link: RoomLink,
        operation: RoomOperation,
    ) -> BoxFuture<'a, Result<RoomResult, Error>> {
        Box::pin(async move {
            let org = link.organization_id();
            match operation {
                RoomOperation::Open => {
                    let room = link.lock(&self.pool, None).await?;
                    if room.active_attempt().is_none() {
                        self.licensed(org)?;
                    }
                    Ok(RoomResult::Open(Box::new(room.open(&self.origin).await?)))
                }
                RoomOperation::Consent(input) => {
                    self.licensed(org)?;
                    link.lock(&self.pool, None).await?.grant(input).await?;
                    Ok(RoomResult::Granted)
                }
                RoomOperation::OptOut => {
                    link.opt_out(&self.pool).await?;
                    Ok(RoomResult::OptedOut(OptOut {
                        status: OptedOut::OptedOut,
                    }))
                }
                RoomOperation::Start(StartAttempt {
                    mode: AttemptMode::Practice,
                }) => {
                    self.licensed(org)?;
                    let room = link.lock(&self.pool, None).await?;
                    Ok(RoomResult::Attempt(room.start_practice().await?))
                }
                RoomOperation::Start(StartAttempt {
                    mode: AttemptMode::Official,
                }) => {
                    self.licensed(org)?;
                    Ok(RoomResult::Attempt(self.start_official(link).await?))
                }
                RoomOperation::End(id) => {
                    let room = link.lock(&self.pool, Some(id)).await?;
                    Ok(RoomResult::Attempt(
                        room.finish(id, room::Finish::Candidate).await?,
                    ))
                }
                RoomOperation::Answer(id, clip) => {
                    Ok(RoomResult::Answer(self.answer(link, id, clip).await?))
                }
                RoomOperation::Recording(id, upload) => {
                    self.record(link, id, upload).await?;
                    Ok(RoomResult::Recorded)
                }
            }
        })
    }
}
