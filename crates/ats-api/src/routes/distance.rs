//! The distance on an application (resume matching spec §§6.5 and 7.3): from the candidate's
//! postal code, else the one in the resume the application is scored from, to the job's. Callers
//! check first that the viewer may see it.

use ats_core::country_packs::{CountryCode, DistanceUnit, Purpose};
use ats_core::geo;
use ats_core::ids::{CandidateId, ConsentId, JobId};
use ats_core::jobs::WorkplaceType;
use ats_core::repo;
use ats_core::repo::applications::Card;
use ats_core::resumes::location::scoring_location;
use ats_core::tenancy::TenantTx;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::ApiError;
use crate::resume_matching_contract::{Distance, DistanceSource, DistanceUnit as UnitName};
use crate::routes::candidates::consent_summaries;

pub(crate) async fn of_application(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    card: &Card,
) -> Result<Option<Distance>, ApiError> {
    let unit = scope.business_unit.id;
    let job = repo::jobs::get(tx, unit, JobId::from_uuid(card.job_id))
        .await?
        .ok_or(ApiError::NotFound)?;
    if job.content.workplace_type == WorkplaceType::Remote {
        return Ok(None);
    }
    let country = job.content.location.country;
    let Some(to) = job
        .content
        .location
        .postal_code
        .and_then(|code| state.geocoder.locate(country, &code))
    else {
        return Ok(None);
    };
    let Some(candidate) =
        repo::candidates::get(tx, unit, CandidateId::from_uuid(card.candidate_id)).await?
    else {
        return Ok(None);
    };
    let unit_country = CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    let home = candidate.country.unwrap_or(unit_country);
    let (from, source) = match &candidate.postal_code {
        Some(code) => (state.geocoder.locate(home, code), DistanceSource::Candidate),
        None => {
            let grant = consent_summaries(
                tx,
                scope,
                std::slice::from_ref(&candidate),
                state.clock.now(),
            )
            .await?
            .get(&candidate.id)
            .and_then(|states| states.get(&Purpose::AiScoring))
            .filter(|consent| consent.is_active())
            .and_then(|consent| consent.latest);
            let Some(grant) = grant else {
                return Ok(None);
            };
            let location = scoring_location(
                tx,
                &state.digest_keys,
                &candidate,
                card.id,
                ConsentId::from_uuid(grant.as_uuid()),
            )
            .await?;
            let from = location.and_then(|location| {
                let country = location
                    .country_code
                    .as_deref()
                    .and_then(CountryCode::parse)
                    .unwrap_or(home);
                state.geocoder.locate(country, &location.postal_code?)
            });
            (from, DistanceSource::Resume)
        }
    };
    let (unit_name, unit) = match scope.business_unit.distance_unit {
        DistanceUnit::Km => (UnitName::Km, DistanceUnit::Km),
        DistanceUnit::Mi => (UnitName::Mi, DistanceUnit::Mi),
    };
    Ok(from.map(|from| Distance {
        value: (geo::distance(from, to, unit) * 10.0).round() / 10.0,
        unit: unit_name,
        source,
    }))
}
