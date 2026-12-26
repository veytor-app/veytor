//! The places of the attempts one process makes at once (spec §6.7): a slow endpoint, or one
//! organization's slow endpoints, cannot take them all.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::ids::{OrganizationId, WebhookEndpointId};

/// The attempts one worker process runs at once.
pub const ATTEMPTS: usize = 32;
/// The most of them one organization holds.
pub const PER_ORGANIZATION: usize = 8;
/// The most of them one endpoint holds.
pub const PER_ENDPOINT: usize = 4;

#[derive(Default)]
struct Held {
    organizations: HashMap<OrganizationId, usize>,
    endpoints: HashMap<WebhookEndpointId, usize>,
}

/// The places of one process, shared by every attempt it makes.
#[derive(Clone, Default)]
pub struct Places(Arc<Mutex<Held>>);

/// One place of an organization and of an endpoint, given back when it is dropped: on success,
/// error, timeout, cancellation, and panic alike.
pub struct Place {
    places: Places,
    organization: OrganizationId,
    endpoint: WebhookEndpointId,
}

impl Places {
    /// A place, or `None` when the organization or the endpoint already holds its most.
    #[must_use]
    pub fn take(&self, organization: OrganizationId, endpoint: WebhookEndpointId) -> Option<Place> {
        let mut held = self.held();
        if held.organizations.get(&organization) >= Some(&PER_ORGANIZATION)
            || held.endpoints.get(&endpoint) >= Some(&PER_ENDPOINT)
        {
            return None;
        }
        *held.organizations.entry(organization).or_default() += 1;
        *held.endpoints.entry(endpoint).or_default() += 1;
        Some(Place {
            places: self.clone(),
            organization,
            endpoint,
        })
    }

    // Each change of the counts is complete under one lock, so a poisoned lock holds true counts.
    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut held = self.places.held();
        give_back(&mut held.organizations, self.organization);
        give_back(&mut held.endpoints, self.endpoint);
    }
}

fn give_back<K: std::hash::Hash + Eq>(counts: &mut HashMap<K, usize>, key: K) {
    if let std::collections::hash_map::Entry::Occupied(mut entry) = counts.entry(key) {
        *entry.get_mut() -= 1;
        if *entry.get() == 0 {
            entry.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;

    proptest! {
        /// Whatever is taken and given back, a place is refused exactly when a limit is full.
        #[test]
        fn the_limits_hold_and_every_place_comes_back(
            steps in prop::collection::vec((0u128..3, 0u128..4, any::<prop::sample::Index>(), any::<bool>()), 0..200)
        ) {
            let places = Places::default();
            let mut taken: Vec<(u128, u128, Place)> = Vec::new();
            for (organization, endpoint, index, give) in steps {
                if give && !taken.is_empty() {
                    taken.swap_remove(index.index(taken.len()));
                    continue;
                }
                // An endpoint belongs to one organization.
                let endpoint = organization * 10 + endpoint;
                let full = taken.iter().filter(|held| held.0 == organization).count()
                    == PER_ORGANIZATION
                    || taken.iter().filter(|held| held.1 == endpoint).count() == PER_ENDPOINT;
                let place = places.take(
                    OrganizationId::from_uuid(Uuid::from_u128(organization)),
                    WebhookEndpointId::from_uuid(Uuid::from_u128(endpoint)),
                );
                prop_assert_eq!(place.is_none(), full);
                taken.extend(place.map(|place| (organization, endpoint, place)));
            }
            drop(taken);
            let held = places.held();
            prop_assert!(held.organizations.is_empty() && held.endpoints.is_empty());
        }
    }
}
