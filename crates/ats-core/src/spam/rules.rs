//! The clustering rules of analytics and spam spec §8.4: who belongs with an application, and
//! where the group goes. Pure functions over what [`super::detect`] read.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use uuid::Uuid;

use super::model::ClusterReason;
use super::synthetic_detector::{
    APPLICATION_BURST_MIN_APPLICATIONS, CLUSTER_MAX_MEMBERS, NETWORK_BURST_MIN_CANDIDATES,
    RESUME_CLUSTER_MIN_CANDIDATES, hamming,
};

/// An application, with whose it is and for which job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Applicant {
    pub application_id: Uuid,
    pub candidate_id: Uuid,
    pub job_id: Uuid,
}

/// The partners of one application, as each rule found them. None of them is in a dismissed
/// cluster, or in a confirmed one without being evidence (§8.4 rule 4).
#[derive(Debug, Default)]
pub struct Partners {
    /// The application's own fingerprint, and those of its near-duplicates, nearest first.
    pub fingerprint: Option<u64>,
    pub near: Vec<(Applicant, u64)>,
    /// The other candidates of its network bucket, within the window.
    pub network: Vec<Applicant>,
    /// The same candidate's other applications, within the window.
    pub burst: Vec<Applicant>,
    /// The partners a person's review rejected as spam.
    pub confirmed: HashSet<Uuid>,
}

/// An application that a qualifying group brings to a cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Joiner {
    pub applicant: Applicant,
    pub reasons: BTreeSet<ClusterReason>,
    /// `64 - d` for the nearest other member, for a near-duplicate.
    pub similarity: Option<i16>,
}

/// The group of `own` and its partners, `own` first, or `None` when it does not qualify
/// (§8.4 rules 4 and 5). A confirmed partner gives its reason and is not a member.
pub fn group(own: Applicant, partners: &Partners) -> Option<Vec<Joiner>> {
    let candidates = |found: &mut dyn Iterator<Item = Uuid>| {
        found
            .chain([own.candidate_id])
            .collect::<HashSet<_>>()
            .len()
    };
    let network = !partners.network.is_empty()
        && candidates(&mut partners.network.iter().map(|p| p.candidate_id))
            >= NETWORK_BURST_MIN_CANDIDATES;
    let burst = partners.burst.len() + 1 >= APPLICATION_BURST_MIN_APPLICATIONS;
    let free = |applicant: &Applicant| !partners.confirmed.contains(&applicant.application_id);
    let resume = candidates(
        &mut partners
            .near
            .iter()
            .filter(|(p, _)| free(p))
            .map(|(p, _)| p.candidate_id),
    ) >= RESUME_CLUSTER_MIN_CANDIDATES;
    let matches = partners
        .near
        .iter()
        .map(|(p, _)| p)
        .chain(&partners.network)
        .chain(&partners.burst)
        .any(|p| !free(p));
    if !(matches || network || burst || resume) {
        return None;
    }

    let mut order = vec![own];
    let mut reasons: HashMap<Uuid, BTreeSet<ClusterReason>> = HashMap::new();
    let mut link = |applicant: &Applicant, reason: ClusterReason| {
        reasons
            .entry(applicant.application_id)
            .or_insert_with(|| {
                if applicant.application_id != own.application_id {
                    order.push(*applicant);
                }
                BTreeSet::new()
            })
            .insert(reason);
    };
    if matches {
        link(&own, ClusterReason::MatchesConfirmedSpam);
    }
    if !partners.near.is_empty() {
        link(&own, ClusterReason::NearDuplicateResume);
    }
    for (partner, _) in partners.near.iter().filter(|(p, _)| free(p)) {
        link(partner, ClusterReason::NearDuplicateResume);
    }
    for (holds, found, reason) in [
        (network, &partners.network, ClusterReason::NetworkBurst),
        (burst, &partners.burst, ClusterReason::ApplicationBurst),
    ] {
        if holds {
            link(&own, reason);
            for partner in found.iter().filter(|p| free(p)) {
                link(partner, reason);
            }
        }
    }

    let mut similarities = HashMap::new();
    if let Some(print) = partners.fingerprint.filter(|_| !partners.near.is_empty()) {
        let distances = nearest_distances(print, &partners.near);
        let similarity =
            |value| i16::try_from(64 - distances[&value]).expect("distance at most three");
        similarities.insert(own.application_id, similarity(print));
        for (partner, value) in &partners.near {
            similarities.insert(partner.application_id, similarity(*value));
        }
    }
    Some(
        order
            .into_iter()
            .map(|applicant| {
                let reasons = reasons
                    .remove(&applicant.application_id)
                    .unwrap_or_default();
                let similarity = similarities.get(&applicant.application_id).copied();
                Joiner {
                    applicant,
                    reasons,
                    similarity,
                }
            })
            .collect(),
    )
}

/// Every partner is within three bits of the trigger, which is itself a neighbor.
/// Count duplicate prints first, then check the closer neighbors once per distinct print.
fn nearest_distances(own: u64, near: &[(Applicant, u64)]) -> HashMap<u64, u32> {
    let mut counts = HashMap::from([(own, 1usize)]);
    for (_, print) in near {
        *counts.entry(*print).or_default() += 1;
    }
    counts
        .iter()
        .map(|(&print, &count)| {
            let distance = if count > 1 {
                0
            } else if print == own {
                near.iter()
                    .map(|(_, other)| hamming(own, *other))
                    .min()
                    .expect("at least one partner")
            } else if (0..64).any(|bit| counts.contains_key(&(print ^ (1 << bit)))) {
                1
            } else if (0..64).any(|first| {
                (first + 1..64)
                    .any(|second| counts.contains_key(&(print ^ (1 << first) ^ (1 << second))))
            }) {
                2
            } else {
                3
            };
            (print, distance)
        })
        .collect()
}

/// An open cluster that holds an application of the group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct OpenCluster {
    /// Microseconds; with the ID it orders clusters from the oldest.
    pub created_at: i64,
    pub id: Uuid,
    pub member_count: usize,
}

/// Where a group goes (§8.4 rule 6).
#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    /// The cluster that absorbs the others, and those it absorbs.
    pub merge: Option<(Uuid, Vec<Uuid>)>,
    /// Newcomers by their position in the list given, for each existing cluster that takes any.
    pub join: BTreeMap<Uuid, Vec<usize>>,
    /// Newcomers of each new cluster.
    pub create: Vec<Vec<usize>>,
}

/// Places `newcomers` applications that are in no open cluster, given the open clusters of the
/// rest of the group. They merge when together they hold at most [`CLUSTER_MAX_MEMBERS`];
/// otherwise every member stays where it is.
pub fn place(clusters: &[OpenCluster], newcomers: usize) -> Placement {
    let mut clusters = clusters.to_vec();
    clusters.sort();
    let held: usize = clusters.iter().map(|c| c.member_count).sum();
    let mut merge = None;
    if clusters.len() > 1 && held <= CLUSTER_MAX_MEMBERS {
        let absorbed = clusters.split_off(1);
        merge = Some((clusters[0].id, absorbed.iter().map(|c| c.id).collect()));
        clusters[0].member_count = held;
    }
    let mut join: BTreeMap<Uuid, Vec<usize>> = BTreeMap::new();
    let mut next = 0;
    for cluster in &clusters {
        let room = CLUSTER_MAX_MEMBERS.saturating_sub(cluster.member_count);
        let take = room.min(newcomers - next);
        if take > 0 {
            join.insert(cluster.id, (next..next + take).collect());
            next += take;
        }
    }
    let create = (next..newcomers)
        .collect::<Vec<_>>()
        .chunks(CLUSTER_MAX_MEMBERS)
        .map(<[usize]>::to_vec)
        .collect();
    Placement {
        merge,
        join,
        create,
    }
}

#[cfg(test)]
mod tests;
