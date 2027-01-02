//! Enterprise AI interviewer (ADR 0026 A5): the question plan contracts, and the invitation and
//! access service. The final room slice installs the service.

pub mod next_step;
mod planning;
pub mod question_plan;

pub use ats_core::interviews::room::{
    AttemptDeadline, EXPIRE_SWEEP_JOB, Finish, LockedRoom, RoomKey, RoomLink, attempt_deadline,
    authenticate, expire, expire_sweep,
};
use ats_core::{
    ai::{Clock, gateway::CONTROL_CHARACTER},
    auth::sessions::StaffPrincipal,
    country_packs::messaging::fill,
    email::{EmailSender, IdempotencyKey, Mailbox, OutboundEmail},
    extensions::{
        interviewer::*,
        license::{EnterpriseFeature, LicenseGate},
    },
    ids::{BusinessUnitId, OrganizationId},
    interviews::room::{self, Mail},
    storage::BoxFuture,
};
use serde::{Deserialize, Deserializer, de::Error as _};
use sqlx::PgPool;
use std::{fmt, sync::Arc};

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

pub struct Interviewer {
    pool: PgPool,
    license: Arc<dyn LicenseGate>,
    key: Option<RoomKey>,
    sender: Arc<dyn EmailSender>,
    origin: String,
    clock: Arc<dyn Clock>,
    planner: Option<planning::Planner>,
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
        }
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
                _ => Err(Error::Disabled),
            }
        })
    }
}
