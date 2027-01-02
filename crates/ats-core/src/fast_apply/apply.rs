//! A public application (career-site-and-fast-apply §7.6, **Order of work**, steps 2 to 4):
//! validation, the admitted upload, and the intake transaction. The caller has already applied
//! the per-IP limit and checked `Origin`, and has read the body.

use crate::spam::network::NetworkKey;
use std::net::IpAddr;
use std::sync::Arc;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use jiff::Timestamp;
use sqlx::PgPool;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use uuid::Uuid;

use crate::ai::Clock;
use crate::ai::clock;
use crate::auth::link_token::LinkToken;
use crate::auth::password_reset::{WINDOW, take_window, window_start};
use crate::auth::throttle::ip_key;
use crate::candidates::identity::{
    DigestKeys, ProofKind, normalize_email, normalize_linkedin_url, normalize_person_tax_id,
    normalize_phone,
};
use crate::candidates::valid_full_name;
use crate::country_packs::privacy::{NoticeLocale, Purpose};
use crate::country_packs::{CountryCode, TaxIdError, TaxIdKind};
use crate::db::DbError;
use crate::fast_apply::form::{self, FormNotice, MAX_RESUME_BYTES};
use crate::fast_apply::intake::{self, IntakeError, NewSubmission, Outcome};
use crate::fast_apply::upload::{self, Admission, UploadError};
use crate::fast_apply::{
    ContactKeyKind, DocumentContentKind, PendingConsent, ShownPrivacyNotice, SubmissionSource,
    SubmissionUpload, SubmittedContact, codes,
};
use crate::ids::{ApplicationSubmissionId, JobId, OrganizationId};
use crate::jobs::DisqualifyingAnswer;
use crate::jobs::public::PublicError;
use crate::storage::{ContentKind, ObjectStore, StorageError};

/// Applications per client IP in one hour (§7.6, step 1).
pub const APPLICATIONS_PER_IP: i32 = 10;
/// "Send a new code" requests per client IP in one hour.
pub const CODE_REQUESTS_PER_IP: i32 = 10;

const MAX_FILE_NAME_CHARS: usize = 255;
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Which per-IP counter a request uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpLimit {
    Application,
    CodeRequest,
}

/// Counts one request from `ip`, or returns how long until the window ends.
pub async fn take_ip(
    pool: &PgPool,
    limit: IpLimit,
    ip: IpAddr,
    now: Timestamp,
) -> Result<Result<(), std::time::Duration>, DbError> {
    use sha2::{Digest, Sha256};
    let (domain, allowed): (&[u8], i32) = match limit {
        IpLimit::Application => (b"veytor.fast-apply.ip.v1\0", APPLICATIONS_PER_IP),
        IpLimit::CodeRequest => (b"veytor.fast-apply.code-ip.v1\0", CODE_REQUESTS_PER_IP),
    };
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(ip_key(ip));
    let key: [u8; 32] = hasher.finalize().into();
    let start = window_start(now);
    let mut connection = pool.acquire().await?;
    if take_window(&mut *connection, &key, start, allowed).await? {
        Ok(Ok(()))
    } else {
        Ok(Err(clock::until(now, clock::add(start, WINDOW))))
    }
}

/// One consent box the applicant ticked, with the notice it showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticked {
    pub purpose: Purpose,
    pub notice_version: u32,
    pub notice_sha256: String,
}

/// The `application` part as sent, before any check. Candidate PII: no `Debug`.
pub struct Application {
    pub full_name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub phone_country_code: Option<String>,
    pub linkedin_url: Option<String>,
    pub tax_id: Option<String>,
    pub locale: NoticeLocale,
    pub form_revision: String,
    pub answers: Vec<(Uuid, DisqualifyingAnswer)>,
    pub consents: Vec<Ticked>,
    pub notice_version: u32,
    pub notice_sha256: String,
    pub utm_source: Option<String>,
    pub referral_code: Option<String>,
    /// The honeypot holds something.
    pub honeypot: bool,
}

/// The `resume` part. The file name is candidate PII.
pub struct Resume {
    pub bytes: Vec<u8>,
    pub file_name: Option<String>,
}

/// One invalid member. It never carries a submitted value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Issue {
    pub pointer: &'static str,
    pub code: &'static str,
    pub message: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("the job was not found")]
    NotFound,
    #[error("a privacy notice changed")]
    NoticeChanged,
    #[error("the application form changed")]
    FormChanged,
    #[error("the application is not valid")]
    Invalid(Vec<Issue>),
    #[error("the file type is not accepted")]
    UnsupportedFile,
    #[error("the file is too large")]
    FileTooLarge,
    /// An upload limit is full. Nothing was stored.
    #[error("too many uploads are in progress")]
    Busy,
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The task that owns the upload and the intake did not finish.
    #[error("the upload task failed")]
    Task,
}

/// The `202` answer: the same form in every case.
#[derive(Debug)]
pub struct Receipt {
    /// `XXXX-XXXX`.
    pub reference: String,
    /// Present exactly when the contact key is the phone.
    pub confirmation_token: Option<LinkToken>,
    /// Present exactly when the contact key is the phone.
    pub challenge_token: Option<LinkToken>,
    /// The stored code challenge whose code is to be sent.
    pub code: Option<Uuid>,
}

/// What a submission needs from its deployment.
#[derive(Clone)]
pub struct Intake {
    pub pool: PgPool,
    pub keys: DigestKeys,
    pub store: Arc<dyn ObjectStore>,
    pub admission: Arc<Admission>,
    /// Times the write of the file.
    pub clock: Arc<dyn Clock>,
    pub public_origin: String,
    /// The key of the submission's network bucket; without one, no mark is written. The API
    /// always has it (`SPAM_NETWORK_KEY` is required).
    pub network_key: Option<NetworkKey>,
}

/// Where a request goes and who sends it.
pub struct Target<'a> {
    pub organization_slug: &'a str,
    pub job_id: JobId,
    pub ip: IpAddr,
    /// The organization has a code channel: a phone can be the contact key.
    pub phone_form: bool,
}

/// Validates the application, then stores it. Every answer that is a [`Receipt`] has the same
/// form, whether the submission was stored, dropped, or filled the honeypot.
pub async fn submit(
    intake: &Intake,
    target: &Target<'_>,
    application: Application,
    resume: Resume,
    now: Timestamp,
) -> Result<Receipt, ApplyError> {
    let form = form::get(
        &intake.pool,
        &intake.keys,
        &intake.public_origin,
        target.organization_slug,
        target.job_id,
        application.locale,
    )
    .await
    .map_err(|error| match error {
        PublicError::NotFound => ApplyError::NotFound,
        PublicError::Db(error) => ApplyError::Db(error),
    })?;
    let offered = Offered {
        organization_id: form.organization_id,
        business_unit_id: form.business_unit_id,
        job_id: Some(target.job_id),
        unit_country: form.unit_country,
        tax_id: form.tax_id.map(|kind| (form.job_country, kind)),
        contact_keys: if target.phone_form {
            ContactKeys::EmailOrPhone
        } else {
            ContactKeys::NoCodeChannel
        },
        privacy_pack: form.privacy_pack,
        privacy_notice: &form.privacy_notice,
        purposes: &form.purposes,
    };
    accept(intake, &offered, target.ip, application, resume, now).await
}

/// Which members of the contact can be the key of a submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ContactKeys {
    EmailOrPhone,
    /// The organization has no code channel.
    NoCodeChannel,
    /// A talent pool submission (career-builder-v2 §5.4).
    EmailOnly,
}

/// What a form offered, which a submission of it is checked against.
pub(super) struct Offered<'a> {
    pub organization_id: OrganizationId,
    pub business_unit_id: crate::ids::BusinessUnitId,
    pub job_id: Option<JobId>,
    pub unit_country: CountryCode,
    /// The job's country and the tax ID it asks for.
    pub tax_id: Option<(CountryCode, TaxIdKind)>,
    pub contact_keys: ContactKeys,
    pub privacy_pack: &'static str,
    pub privacy_notice: &'a FormNotice,
    pub purposes: &'a [(Purpose, FormNotice)],
}

/// Validates what was sent against what was offered, then stores it.
pub(super) async fn accept(
    intake: &Intake,
    offered: &Offered<'_>,
    ip: IpAddr,
    application: Application,
    resume: Resume,
    now: Timestamp,
) -> Result<Receipt, ApplyError> {
    let kind = content_kind(&resume.bytes)?;
    let valid = validate(&intake.keys, offered, &application)?;
    let pending_consents = consents(offered, &application)?;

    let reference = reference();
    let by_phone = valid.contact_key_kind == ContactKeyKind::Phone;
    let receipt = Receipt {
        reference: format!("{}-{}", &reference[..4], &reference[4..]),
        confirmation_token: by_phone.then(LinkToken::generate),
        challenge_token: by_phone.then(LinkToken::generate),
        code: None,
    };
    if application.honeypot {
        return Ok(receipt);
    }
    // Waits for the permit of an application ahead of it, holding no database connection.
    let Some(permit) = intake
        .admission
        .acquire(offered.organization_id, upload::UPLOAD_WAIT)
        .await
    else {
        return Err(ApplyError::Busy);
    };

    let task = Stored {
        intake: intake.clone(),
        organization: offered.organization_id,
        ip,
        now,
        file_name: resume.file_name.as_deref().and_then(clean_file_name),
        bytes: resume.bytes,
        kind,
        receipt,
        submission: Pending {
            business_unit_id: offered.business_unit_id,
            job_id: offered.job_id,
            reference,
            valid,
            form_revision: application.form_revision,
            answers: application.answers,
            privacy_notice: ShownPrivacyNotice {
                pack: offered.privacy_pack.to_owned(),
                version: offered.privacy_notice.version,
                locale: application.locale,
                sha256: offered.privacy_notice.sha256.clone(),
            },
            utm_source: application.utm_source,
            referral_code: application.referral_code,
            pending_consents,
        },
    };
    // The task owns the permit: a client that goes away neither cancels the work nor frees the
    // place before the work ends (ADR 0014 A5).
    tokio::spawn(async move {
        let _permit = permit;
        task.run().await
    })
    .await
    .map_err(|_| ApplyError::Task)?
}

struct Valid {
    contact_key_kind: ContactKeyKind,
    contact_key_digest: [u8; 32],
    contact: SubmittedContact,
    tax_id: Option<(String, [u8; 32])>,
}

struct Pending {
    business_unit_id: crate::ids::BusinessUnitId,
    job_id: Option<JobId>,
    reference: String,
    valid: Valid,
    form_revision: String,
    answers: Vec<(Uuid, DisqualifyingAnswer)>,
    privacy_notice: ShownPrivacyNotice,
    utm_source: Option<String>,
    referral_code: Option<String>,
    pending_consents: Vec<PendingConsent>,
}

struct Stored {
    intake: Intake,
    organization: OrganizationId,
    ip: IpAddr,
    now: Timestamp,
    file_name: Option<String>,
    bytes: Vec<u8>,
    kind: ContentKind,
    receipt: Receipt,
    submission: Pending,
}

impl Stored {
    async fn run(self) -> Result<Receipt, ApplyError> {
        let Stored {
            intake,
            organization,
            ip,
            now,
            file_name,
            bytes,
            kind,
            mut receipt,
            submission,
        } = self;
        let upload = upload::Upload {
            organization,
            business_unit_id: submission.business_unit_id,
            bytes: &bytes,
            kind,
        };
        let staged = upload::stage(
            &intake.pool,
            intake.store.as_ref(),
            &upload,
            intake.clock.as_ref(),
        )
        .await
        .map_err(|error| match error {
            UploadError::Db(error) => ApplyError::Db(error),
            UploadError::Storage(error) => ApplyError::Storage(error),
        })?;
        let (source, source_detail) = attribution(submission.utm_source.as_deref());
        let new = NewSubmission {
            id: ApplicationSubmissionId::from_uuid(Uuid::new_v4()),
            business_unit_id: submission.business_unit_id,
            job_id: submission.job_id,
            orphan_id: staged.orphan_id,
            reference: submission.reference,
            contact_key_kind: submission.valid.contact_key_kind,
            contact_key_digest: submission.valid.contact_key_digest,
            submitted_contact: submission.valid.contact,
            tax_id: submission.valid.tax_id,
            upload: SubmissionUpload {
                object_key: staged.object_key.as_str().to_owned(),
                content_kind: document_kind(kind)?,
                size_bytes: staged.object.size_bytes,
                sha256: staged.object.sha256,
                file_name,
            },
            confirmation_token_sha256: receipt
                .confirmation_token
                .as_ref()
                .map(|token| codes::confirmation_token_hash(token.expose())),
            challenge_token: receipt.challenge_token.clone(),
            form_revision: submission.form_revision,
            answers: submission.answers,
            privacy_notice: submission.privacy_notice,
            source,
            source_detail,
            referral_code: submission.referral_code,
            pending_consents: submission.pending_consents,
        };
        let outcome = intake::store(
            &intake.pool,
            &intake.keys,
            organization,
            &new,
            intake::Sender {
                ip,
                network: intake.network_key.as_ref(),
            },
            &intake.public_origin,
            now,
        )
        .await
        .map_err(|error| match error {
            IntakeError::NotFound => ApplyError::NotFound,
            IntakeError::FormChanged => ApplyError::FormChanged,
            IntakeError::AnswersInvalid => invalid(
                "/knockout_answers",
                "knockout_answers.mismatch",
                "Answer each question of the form once.",
            ),
            IntakeError::UploadLost => ApplyError::Task,
            IntakeError::Db(error) => ApplyError::Db(error),
        })?;
        if let Outcome::Stored { code } = outcome {
            receipt.code = code;
        }
        Ok(receipt)
    }
}

pub(super) fn invalid(
    pointer: &'static str,
    code: &'static str,
    message: &'static str,
) -> ApplyError {
    ApplyError::Invalid(vec![Issue {
        pointer,
        code,
        message,
    }])
}

/// The kind of the resume by its magic bytes, within the size limit.
pub fn content_kind(bytes: &[u8]) -> Result<ContentKind, ApplyError> {
    if bytes.len() as u64 > MAX_RESUME_BYTES {
        return Err(ApplyError::FileTooLarge);
    }
    match ContentKind::detect(bytes) {
        Some(
            kind @ (ContentKind::Pdf | ContentKind::Docx | ContentKind::Jpeg | ContentKind::Png),
        ) => Ok(kind),
        _ => Err(ApplyError::UnsupportedFile),
    }
}

pub fn document_kind(kind: ContentKind) -> Result<DocumentContentKind, ApplyError> {
    DocumentContentKind::parse(kind.as_str()).ok_or(ApplyError::UnsupportedFile)
}

/// Every invalid member of the contact, or the normalized values.
fn validate(
    keys: &DigestKeys,
    offered: &Offered<'_>,
    application: &Application,
) -> Result<Valid, ApplyError> {
    let mut issues = Vec::new();
    let mut issue = |pointer, code, message| {
        issues.push(Issue {
            pointer,
            code,
            message,
        });
    };
    // A blank member is an absent one.
    let given = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };

    let full_name = match valid_full_name(&application.full_name) {
        Ok(name) => name,
        Err(problem) => {
            issue(problem.pointer, problem.code, problem.message);
            String::new()
        }
    };
    let email_given = given(&application.email);
    let email = email_given.as_deref().and_then(normalize_email);
    if email_given.is_some() && email.is_none() {
        issue("/email", "email.invalid_format", "Enter an email address.");
    }
    let phone_country = match given(&application.phone_country_code) {
        None => None,
        Some(code) => {
            let parsed = CountryCode::parse(&code);
            if parsed.is_none() {
                issue(
                    "/phone_country_code",
                    "phone_country_code.unknown",
                    "Choose an officially assigned ISO 3166-1 alpha-2 country code.",
                );
            }
            parsed
        }
    };
    let phone_given = given(&application.phone);
    let phone = phone_given.as_deref().and_then(|phone| {
        normalize_phone(phone, Some(phone_country.unwrap_or(offered.unit_country)))
            .map_err(|error| {
                issue(
                    "/phone",
                    error.code(),
                    "Enter a phone number with its country code.",
                );
            })
            .ok()
    });
    let linkedin_url = given(&application.linkedin_url).and_then(|url| {
        normalize_linkedin_url(&url)
            .map_err(|error| {
                issue(
                    "/linkedin_url",
                    error.code(),
                    "Enter a LinkedIn profile URL.",
                );
            })
            .ok()
    });
    let tax_id = given(&application.tax_id).and_then(|value| {
        let valid = match offered.tax_id {
            Some((country, kind)) => normalize_person_tax_id(country, kind.as_str(), &value),
            None => Err(TaxIdError::UnsupportedKind),
        };
        match valid {
            Ok(valid) => {
                let digest = keys.tax_id_digest(
                    offered.organization_id,
                    valid.kind().as_str(),
                    valid.normalized(),
                );
                Some((valid.kind().as_str().to_owned(), digest.to_array()))
            }
            Err(error) => {
                let code = match error {
                    TaxIdError::UnsupportedKind => "tax_id.unsupported_kind",
                    TaxIdError::InvalidFormat => "tax_id.invalid_format",
                    TaxIdError::InvalidChecksum => "tax_id.invalid_checksum",
                    TaxIdError::InvalidValue => "tax_id.invalid_value",
                };
                issue("/tax_id", code, "Check the tax ID.");
                None
            }
        }
    });

    // The email when given, else the phone, and the phone only where a code can reach it.
    let contact_key = match (&email_given, &phone_given, offered.contact_keys) {
        (Some(_), _, _) => email
            .clone()
            .map(|email| (ContactKeyKind::Email, ProofKind::Email, email)),
        (None, Some(_), ContactKeys::EmailOrPhone) => phone
            .clone()
            .map(|phone| (ContactKeyKind::Phone, ProofKind::Phone, phone)),
        (None, _, ContactKeys::EmailOnly) => {
            issue("/email", "email.required", "Enter an email address.");
            None
        }
        _ => {
            issue(
                "/email",
                "contact.required",
                "Enter an email address: this organization cannot send codes to phones.",
            );
            None
        }
    };
    match contact_key {
        Some((contact_key_kind, proof, value)) if issues.is_empty() => {
            let digest = keys.proof_key_digest(offered.organization_id, proof, &value);
            Ok(Valid {
                contact_key_kind,
                contact_key_digest: digest.to_array(),
                contact: SubmittedContact {
                    full_name,
                    email,
                    country_code: phone
                        .is_some()
                        .then_some(phone_country)
                        .flatten()
                        .map(|country| country.as_str().to_owned()),
                    phone,
                    linkedin_url,
                },
                tax_id,
            })
        }
        _ => Err(ApplyError::Invalid(issues)),
    }
}

/// The ticked purposes to grant at confirmation. The notice and every consent must name the
/// current texts.
fn consents(
    offered: &Offered<'_>,
    application: &Application,
) -> Result<Vec<PendingConsent>, ApplyError> {
    if application.notice_version != offered.privacy_notice.version
        || application.notice_sha256 != offered.privacy_notice.sha256
    {
        return Err(ApplyError::NoticeChanged);
    }
    let mut pending: Vec<PendingConsent> = Vec::new();
    for ticked in &application.consents {
        let Some((_, notice)) = offered
            .purposes
            .iter()
            .find(|(purpose, _)| *purpose == ticked.purpose)
        else {
            return Err(invalid(
                "/consents",
                "consents.unknown_purpose",
                "This purpose is not offered.",
            ));
        };
        if pending.iter().any(|p| p.purpose == ticked.purpose) {
            return Err(invalid(
                "/consents",
                "consents.duplicate",
                "Name each purpose once.",
            ));
        }
        if ticked.notice_version != notice.version || ticked.notice_sha256 != notice.sha256 {
            return Err(ApplyError::NoticeChanged);
        }
        pending.push(PendingConsent {
            purpose: ticked.purpose,
            notice_pack_id: offered.privacy_pack.to_owned(),
            notice_version: notice.version,
            notice_sha256: notice.sha256.clone(),
            locale: application.locale,
        });
    }
    Ok(pending)
}

/// Eight Crockford base-32 characters from the operating system's random source.
fn reference() -> String {
    let mut bytes = [0; 8];
    OsRng.fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|byte| char::from(CROCKFORD[usize::from(byte % 32)]))
        .collect()
}

/// The name without control and format characters, so it cannot display as another extension.
pub fn clean_file_name(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .filter(|c| {
            !matches!(
                c.general_category(),
                GeneralCategory::Control | GeneralCategory::Format
            )
        })
        .take(MAX_FILE_NAME_CHARS)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// §7.7: a `utm_source` means a job board; its value is kept when it has the expected form.
/// A referral code, resolved where the submission is stored, replaces it.
fn attribution(utm_source: Option<&str>) -> (SubmissionSource, Option<String>) {
    match utm_source {
        Some(source) if !source.is_empty() => {
            let kept = source.len() <= 40
                && source
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b));
            (SubmissionSource::JobBoard, kept.then(|| source.to_owned()))
        }
        _ => (SubmissionSource::CareerSite, None),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_file_name_cannot_display_as_another_extension() {
        assert_eq!(
            clean_file_name("cv\u{202E}fdp\u{200B}.exe\u{7}").as_deref(),
            Some("cvfdp.exe")
        );
        assert_eq!(clean_file_name("\u{200B}\n"), None);
    }

    #[test]
    fn attribution_follows_the_utm_source() {
        assert_eq!(attribution(None), (SubmissionSource::CareerSite, None));
        assert_eq!(
            attribution(Some("job_feed")),
            (SubmissionSource::JobBoard, Some("job_feed".to_owned()))
        );
        assert_eq!(
            attribution(Some("Not Kept")),
            (SubmissionSource::JobBoard, None)
        );
    }

    proptest! {
        #[test]
        fn a_stored_file_name_is_short_and_has_no_control_character(name in any::<String>()) {
            if let Some(cleaned) = clean_file_name(&name) {
                prop_assert!(cleaned.chars().count() <= MAX_FILE_NAME_CHARS);
                prop_assert!(!cleaned.chars().any(char::is_control));
            }
        }

        #[test]
        fn a_reference_has_eight_crockford_characters(_ in 0..50u8) {
            let value = reference();
            prop_assert_eq!(value.len(), 8);
            prop_assert!(value.bytes().all(|b| CROCKFORD.contains(&b)));
        }
    }
}
