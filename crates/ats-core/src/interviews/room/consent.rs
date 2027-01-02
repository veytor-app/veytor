use super::revoke::Change;
use super::*;
use crate::{
    country_packs::{CountryPackRegistry, NoticeKind, NoticeLocale},
    extensions::interviewer::{
        ConsentInput, InterviewAttempts, InterviewRoom, RoomConsent, RoomNotice, RoomNotices,
    },
    ids::ConsentId,
    portal::overview::PortalContext,
    privacy::{
        audit::{Actor, AuditEvent},
        consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity, next_occurred_at},
    },
};

impl LockedRoom {
    async fn context(&mut self) -> Result<PortalContext, Error> {
        PortalContext::for_candidate(&mut self.tx, self.candidate.clone())
            .await?
            .ok_or(Error::InvalidToken)
    }

    pub async fn open(mut self, origin: &str) -> Result<InterviewRoom, Error> {
        let context = self.context().await?;
        let locale = NoticeLocale::parse(&self.state.locale).ok_or(Error::Unavailable)?;
        let values = context.notice_values(origin);
        let render = |kind| {
            let notice = context.profile.notices.get(kind, locale);
            RoomNotice {
                version: notice.version(),
                sha256: notice.sha256_hex(),
                text: notice.render(&values),
            }
        };
        let disclosure = CountryPackRegistry::packs()
            .iter()
            .find(|p| p.id() == context.profile.notices.pack())
            .and_then(|p| {
                p.interview_disclosures()
                    .iter()
                    .find(|d| d.locale == locale)
            })
            .ok_or(Error::Unavailable)?;
        let job = self.job_id();
        let title = repo::jobs::get(&mut self.tx, self.link.unit, job)
            .await?
            .ok_or(Error::Unavailable)?
            .content
            .title;
        let room = InterviewRoom {
            organization_name: context.organization.name,
            job_title: title,
            locale: self.state.locale.clone(),
            status: self.status(),
            notices: RoomNotices {
                privacy: render(NoticeKind::Privacy),
                interview_recording: render(NoticeKind::Purpose(Purpose::InterviewRecording)),
                ai_disclosure: RoomNotice {
                    version: disclosure.version,
                    sha256: disclosure.sha256_hex(),
                    text: disclosure.text.to_owned(),
                },
            },
            consent: if self.consent.is_some() {
                RoomConsent::Active
            } else {
                RoomConsent::None
            },
            attempts: InterviewAttempts {
                practice_used: self.state.practice_attempts_used as u16,
                official_used: self.state.official_attempts_used as u16,
                max_practice: self.state.max_practice_attempts as u16,
                max_official: self.state.max_official_attempts as u16,
            },
            current_attempt: None,
            expires_at: self.expires_at().to_string(),
        };
        self.commit().await?;
        Ok(room)
    }

    pub async fn grant(mut self, input: ConsentInput) -> Result<(), Error> {
        if !self.is_open() || self.now >= self.expires_at() {
            return Err(Error::StateConflict);
        }
        let unit = self.link.unit;
        let candidate = self.link.candidate;
        if repo::privacy_requests::erasure_scheduled(&mut self.tx, unit, candidate).await? {
            return Err(Error::StateConflict);
        }
        let context = self.context().await?;
        let locale = NoticeLocale::parse(&self.state.locale).ok_or(Error::Unavailable)?;
        let purpose = Purpose::InterviewRecording;
        let notice = context
            .profile
            .notices
            .get(NoticeKind::Purpose(purpose), locale);
        if notice.version() != input.notice_version
            || notice.sha256_hex() != input.notice_sha256
            || notice.version() < context.min_valid_version(purpose)
        {
            return Err(Error::NoticeChanged);
        }
        let latest = repo::privacy_consents::latest(&mut self.tx, unit, candidate, purpose).await?;
        // A retry of the grant already on the ledger writes nothing.
        let repeated = self.consent.is_some()
            && latest.as_ref().is_some_and(|row| {
                row.action == ConsentAction::Granted
                    && row.source == ConsentSource::InterviewRoom
                    && row.notice.version == notice.version()
                    && row.notice.sha256 == notice.sha256_hex()
            });
        if repeated {
            return self.commit().await;
        }
        let record = ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose,
            action: ConsentAction::Granted,
            source: ConsentSource::InterviewRoom,
            notice: NoticeIdentity {
                pack: notice.pack().as_str().to_owned(),
                version: notice.version(),
                locale,
                sha256: notice.sha256_hex(),
            },
            evidence_message_id: None,
            expires_at: None,
            occurred_at: next_occurred_at(latest.map(|r| r.occurred_at), self.now),
        };
        repo::privacy_consents::append(&mut self.tx, &record).await?;
        self.audit(
            Actor::Candidate(candidate),
            AuditEvent::ConsentGrantedInRoom {
                interview_id: self.link.interview,
                consent_id: record.id,
                notice_version: notice.version(),
            },
        )
        .await?;
        self.commit().await
    }
}

impl RoomLink {
    pub async fn opt_out(&self, pool: &PgPool) -> Result<(), Error> {
        let mut room = self.lock_with(pool, None, true).await?;
        room.change(Change::OptOut, Actor::Candidate(self.candidate))
            .await?;
        let input = OptOutNotice {
            organization_id: self.org.as_uuid(),
            business_unit_id: self.unit.as_uuid(),
            interview_id: self.interview.as_uuid(),
        };
        crate::talent::queue::enqueue(
            room.tx.conn(),
            OPT_OUT_NOTICE_JOB,
            &input,
            std::time::Duration::ZERO,
        )
        .await?;
        room.commit().await
    }
}

/// The final room worker retries this ID-only task independently of candidate access.
pub const OPT_OUT_NOTICE_JOB: &str = "interviews.opt_out_notice";

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct OptOutNotice {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub interview_id: Uuid,
}
