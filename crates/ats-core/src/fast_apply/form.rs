//! The application form of an open job (career-site-and-fast-apply §7.6): a public read.

use sqlx::PgPool;

use crate::candidates::identity::DigestKeys;
use crate::candidates::{effective_profile, retention_days};
use crate::country_packs::privacy::{NoticeKind, NoticeLocale, NoticeValues, Purpose};
use crate::country_packs::{CountryCode, CountryPackRegistry, TaxIdKind};
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::jobs::JobLanguage;
use crate::jobs::public::PublicError;
use crate::repo::job_public;
use crate::tenancy::PublicReadTx;

/// The purposes the form offers, each unticked by default.
pub const PURPOSES: [Purpose; 2] = [Purpose::AiScoring, Purpose::TalentPool];

/// The largest resume the form takes: 10 MiB.
pub const MAX_RESUME_BYTES: u64 = 10 * 1024 * 1024;

/// A knockout question as the form shows it: never its disqualifying answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormQuestion {
    pub id: uuid::Uuid,
    pub question: String,
}

/// A notice as the form shows it. `sha256` is the template's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormNotice {
    pub version: u32,
    pub sha256: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationForm {
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    pub unit_country: CountryCode,
    pub job_country: CountryCode,
    pub job_id: JobId,
    pub title: String,
    pub language: JobLanguage,
    pub form_revision: String,
    pub knockout_questions: Vec<FormQuestion>,
    pub tax_id: Option<TaxIdKind>,
    pub controller_display_name: String,
    pub privacy_contact_email: Option<String>,
    pub privacy_pack: &'static str,
    pub privacy_notice: FormNotice,
    pub purposes: Vec<(Purpose, FormNotice)>,
}

/// The form of the open job `id` of the organization with `slug`, its notices in `locale`.
/// `origin` is the public origin the portal address in the notices starts with.
/// `NotFound` for every case in which the public job page finds nothing.
pub async fn get(
    pool: &PgPool,
    keys: &DigestKeys,
    origin: &str,
    slug: &str,
    id: JobId,
    locale: NoticeLocale,
) -> Result<ApplicationForm, PublicError> {
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let row = job_public::get_form(&mut tx, id).await?;
    tx.commit().await?;
    let row = row.ok_or(PublicError::NotFound)?;

    // The applicant's country is not known yet, so the controller's own profile governs.
    let profile = effective_profile(row.unit_country, None);
    let values = NoticeValues {
        organization_name: row.organization_name,
        business_unit_name: row.unit_name,
        privacy_contact: row.privacy_contact_email.clone().unwrap_or_default(),
        retention_days: retention_days(&profile, row.retention_days),
        portal_url: format!("{origin}{}", crate::portal::portal_path(slug)),
    };
    let notice = |kind| {
        let notice = profile.notices.get(kind, locale);
        FormNotice {
            version: notice.version(),
            sha256: notice.sha256_hex(),
            text: notice.render(&values),
        }
    };
    Ok(ApplicationForm {
        organization_id,
        business_unit_id: row.business_unit_id,
        unit_country: row.unit_country,
        job_country: row.job_country,
        job_id: id,
        title: row.title,
        language: row.language,
        form_revision: keys.form_revision(organization_id, &row.knockout_questions),
        knockout_questions: row
            .knockout_questions
            .into_iter()
            .map(|question| FormQuestion {
                id: question.id,
                question: question.question,
            })
            .collect(),
        tax_id: CountryPackRegistry::for_country(row.job_country)
            .application_tax_id(row.job_country),
        controller_display_name: row.display_name,
        privacy_contact_email: row.privacy_contact_email,
        privacy_pack: profile.pack.as_str(),
        privacy_notice: notice(NoticeKind::Privacy),
        purposes: PURPOSES
            .into_iter()
            .map(|purpose| (purpose, notice(NoticeKind::Purpose(purpose))))
            .collect(),
    })
}
