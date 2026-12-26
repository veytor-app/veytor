//! The distance on an application (resume matching spec §§6.5 and 7.3): from the candidate's
//! postal code, else the one in the resume the application is scored from, to the job's. Callers
//! check first that the viewer may see it.

use std::collections::HashMap;

use ats_core::country_packs::{CountryCode, DistanceUnit};
use ats_core::geo;
use ats_core::jobs::WorkplaceType;
use ats_core::repo;
use ats_core::repo::applications::Card;
use ats_core::resumes::location::scoring_locations;
use ats_core::resumes::staff::application_documents;
use ats_core::tenancy::TenantTx;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::ApiError;
use crate::resume_matching_contract::{Distance, DistanceSource, DistanceUnit as UnitName};

pub(crate) async fn of_application(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    card: &Card,
) -> Result<Option<Distance>, ApiError> {
    Ok(of_cards(tx, state, scope, &[card], None)
        .await?
        .remove(&card.id))
}

/// The distance of each of `cards` that has one, by application, read in sets. `documents` is the
/// resume document of each application ([`resumes::application_documents`]) for a caller that has
/// read it; otherwise it is read for the cards that need it.
///
/// [`resumes::application_documents`]: ats_core::resumes::staff::application_documents
pub(crate) async fn of_cards(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    cards: &[&Card],
    documents: Option<&HashMap<Uuid, Uuid>>,
) -> Result<HashMap<Uuid, Distance>, ApiError> {
    let unit = scope.business_unit.id;
    let mut job_ids: Vec<Uuid> = cards.iter().map(|card| card.job_id).collect();
    job_ids.sort_unstable();
    job_ids.dedup();
    let jobs = repo::jobs::get_many(tx, unit, &job_ids).await?;
    if jobs.len() != job_ids.len() {
        return Err(ApiError::NotFound);
    }
    // Where each job with a place is: a remote job, or one the geocoder cannot place, has none.
    let places: HashMap<Uuid, _> = jobs
        .into_iter()
        .filter(|job| job.content.workplace_type != WorkplaceType::Remote)
        .filter_map(|job| {
            let country = job.content.location.country;
            let code = job.content.location.postal_code?;
            Some((job.id.as_uuid(), state.geocoder.locate(country, &code)?))
        })
        .collect();
    let candidate_ids: Vec<Uuid> = cards
        .iter()
        .filter(|card| places.contains_key(&card.job_id))
        .map(|card| card.candidate_id)
        .collect();
    if candidate_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let candidates: HashMap<Uuid, _> = repo::candidates::get_many(tx, unit, &candidate_ids)
        .await?
        .into_iter()
        .map(|candidate| (candidate.id.as_uuid(), candidate))
        .collect();
    let unit_country = CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;

    // A candidate with no postal code is placed by the resume the application is scored from.
    let unplaced: Vec<Uuid> = cards
        .iter()
        .filter(|card| {
            places.contains_key(&card.job_id)
                && candidates
                    .get(&card.candidate_id)
                    .is_some_and(|candidate| candidate.postal_code.is_none())
        })
        .map(|card| card.id)
        .collect();
    let read;
    let documents = match documents {
        Some(documents) => documents,
        None if unplaced.is_empty() => &HashMap::new(),
        None => {
            read = application_documents(tx, &state.digest_keys, unit, &unplaced).await?;
            &read
        }
    };
    let scored_from: Vec<Uuid> = unplaced
        .iter()
        .filter_map(|application| documents.get(application).copied())
        .collect();
    let locations = scoring_locations(tx, unit, &scored_from, state.clock.now()).await?;

    let (unit_name, distance_unit) = match scope.business_unit.distance_unit {
        DistanceUnit::Km => (UnitName::Km, DistanceUnit::Km),
        DistanceUnit::Mi => (UnitName::Mi, DistanceUnit::Mi),
    };
    Ok(cards
        .iter()
        .filter_map(|card| {
            let to = *places.get(&card.job_id)?;
            let candidate = candidates.get(&card.candidate_id)?;
            let home = candidate.country.unwrap_or(unit_country);
            let (from, source) = match &candidate.postal_code {
                Some(code) => (state.geocoder.locate(home, code), DistanceSource::Candidate),
                None => {
                    let location = documents
                        .get(&card.id)
                        .and_then(|document| locations.get(document));
                    let from = location.and_then(|location| {
                        let country = location
                            .country_code
                            .as_deref()
                            .and_then(CountryCode::parse)
                            .unwrap_or(home);
                        state
                            .geocoder
                            .locate(country, location.postal_code.as_deref()?)
                    });
                    (from, DistanceSource::Resume)
                }
            };
            let distance = Distance {
                value: (geo::distance(from?, to, distance_unit) * 10.0).round() / 10.0,
                unit: unit_name,
                source,
            };
            Some((card.id, distance))
        })
        .collect())
}
