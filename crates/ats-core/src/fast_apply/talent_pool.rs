//! The talent pool intake (career-builder-v2 §5.4): a submission without a job, from the form
//! behind a published career site's `TalentPoolCta`. It is stored, confirmed and disposed of as
//! an application is, in the same table.

use std::net::IpAddr;

use jiff::Timestamp;
use sqlx::PgPool;

use crate::candidates::identity::DigestKeys;
use crate::candidates::{effective_profile, retention_days};
use crate::career_site::document::{CareerSiteBlock, CareerSiteDocument};
use crate::career_site::revisions::is_valid_slug;
use crate::country_packs::CountryCode;
use crate::country_packs::privacy::{NoticeKind, NoticeLocale, NoticeValues, Purpose};
use crate::db::DbError;
use crate::fast_apply::apply::{
    self, Application, ApplyError, ContactKeys, Intake, Offered, Receipt, Resume,
};
use crate::fast_apply::form::{FormNotice, PURPOSES};
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::jobs::public::PublicError;
use crate::repo::career_site_public;
use crate::tenancy::PublicReadTx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TalentPoolForm {
    pub organization_id: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    pub unit_country: CountryCode,
    /// The revision of an empty question list.
    pub form_revision: String,
    pub controller_display_name: String,
    pub privacy_contact_email: Option<String>,
    pub privacy_pack: &'static str,
    pub privacy_notice: FormNotice,
    pub purposes: Vec<(Purpose, FormNotice)>,
}

/// The form of the published site `site_slug`, its notices in `locale`. `NotFound` unless the
/// published revision holds a `TalentPoolCta` and the unit is not archived, so the form exists
/// exactly when the button does.
pub async fn form(
    pool: &PgPool,
    keys: &DigestKeys,
    origin: &str,
    slug: &str,
    site_slug: &str,
    locale: NoticeLocale,
) -> Result<TalentPoolForm, PublicError> {
    // No stored slug is anything else, and PostgreSQL refuses a NUL.
    if !is_valid_slug(site_slug) {
        return Err(PublicError::NotFound);
    }
    let organization_id = crate::organizations::public_id_by_slug(pool, slug)
        .await?
        .ok_or(PublicError::NotFound)?;
    let mut tx = PublicReadTx::begin(pool, organization_id).await?;
    let row = career_site_public::get_intake(&mut tx, site_slug).await?;
    tx.commit().await?;
    let row = row.ok_or(PublicError::NotFound)?;
    let unknown = |column: &'static str| DbError::Query(column.into());
    let document: CareerSiteDocument = serde_json::from_str(&row.document)
        .map_err(|_| unknown("career_site_revisions.career_site_schema_json"))?;
    let has_button = document
        .blocks
        .iter()
        .any(|block| matches!(block, CareerSiteBlock::TalentPoolCta { .. }));
    if !has_button {
        return Err(PublicError::NotFound);
    }
    let unit_country = CountryCode::parse(&row.unit_country)
        .ok_or_else(|| unknown("business_units.country_code"))?;

    // As on the application form, the controller's own profile governs.
    let profile = effective_profile(unit_country, None);
    let values = NoticeValues {
        organization_name: row.organization_name,
        business_unit_name: row.unit_name,
        privacy_contact: row.privacy_contact_email.clone().unwrap_or_default(),
        retention_days: retention_days(
            &profile,
            row.retention_days.and_then(|days| u32::try_from(days).ok()),
        ),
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
    Ok(TalentPoolForm {
        organization_id,
        business_unit_id: row.business_unit_id,
        unit_country,
        form_revision: keys.form_revision(organization_id, &[]),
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

/// Where a submission goes and who sends it.
pub struct Target<'a> {
    pub organization_slug: &'a str,
    pub career_site_slug: &'a str,
    pub ip: IpAddr,
}

/// Validates the submission, then stores it, as [`apply::submit`] does an application. The
/// caller passes no answers, tax ID, referral code or `utm_source`.
pub async fn submit(
    intake: &Intake,
    target: &Target<'_>,
    application: Application,
    resume: Resume,
    now: Timestamp,
) -> Result<Receipt, ApplyError> {
    let form = form(
        &intake.pool,
        &intake.keys,
        &intake.public_origin,
        target.organization_slug,
        target.career_site_slug,
        application.locale,
    )
    .await
    .map_err(|error| match error {
        PublicError::NotFound => ApplyError::NotFound,
        PublicError::Db(error) => ApplyError::Db(error),
    })?;
    // Without this consent the submission has no purpose.
    if !application
        .consents
        .iter()
        .any(|consent| consent.purpose == Purpose::TalentPool)
    {
        return Err(apply::invalid(
            "/consents",
            "consents.talent_pool_required",
            "Accept the talent pool notice.",
        ));
    }
    let offered = Offered {
        organization_id: form.organization_id,
        business_unit_id: form.business_unit_id,
        job_id: None,
        unit_country: form.unit_country,
        tax_id: None,
        contact_keys: ContactKeys::EmailOnly,
        privacy_pack: form.privacy_pack,
        privacy_notice: &form.privacy_notice,
        purposes: &form.purposes,
    };
    apply::accept(intake, &offered, target.ip, application, resume, now).await
}
