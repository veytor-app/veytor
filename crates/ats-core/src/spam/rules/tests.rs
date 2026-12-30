use proptest::prelude::*;

use super::*;
use crate::spam::synthetic_detector::is_near_duplicate;

fn applicant(candidate: u128, application: u128) -> Applicant {
    Applicant {
        application_id: Uuid::from_u128(application),
        candidate_id: Uuid::from_u128(candidate),
        job_id: Uuid::from_u128(1),
    }
}

fn others(range: std::ops::Range<u128>) -> Vec<Applicant> {
    range.map(|n| applicant(n, n)).collect()
}

fn members(group: &Option<Vec<Joiner>>) -> usize {
    group.as_ref().map_or(0, Vec::len)
}

#[test]
fn a_network_burst_needs_five_candidates() {
    let own = applicant(100, 100);
    for (found, expected) in [(3, 0), (4, 5)] {
        let partners = Partners {
            network: others(0..found),
            ..Partners::default()
        };
        assert_eq!(members(&group(own, &partners)), expected, "{found}");
    }
}

#[test]
fn an_application_burst_needs_ten_applications() {
    let own = applicant(100, 100);
    for (found, expected) in [(8, 0), (9, 10)] {
        let partners = Partners {
            burst: (0..found).map(|n| applicant(100, n)).collect(),
            ..Partners::default()
        };
        assert_eq!(members(&group(own, &partners)), expected, "{found}");
    }
}

#[test]
fn a_confirmed_partner_needs_no_minimum_and_does_not_join() {
    let own = applicant(100, 100);
    let spam = applicant(1, 1);
    let partners = Partners {
        fingerprint: Some(0),
        near: vec![(spam, 1)],
        confirmed: HashSet::from([spam.application_id]),
        ..Partners::default()
    };
    assert_eq!(
        group(own, &partners),
        Some(vec![Joiner {
            applicant: own,
            reasons: BTreeSet::from([
                ClusterReason::NearDuplicateResume,
                ClusterReason::MatchesConfirmedSpam,
            ]),
            similarity: Some(63),
        }])
    );
}

#[test]
fn a_burst_that_does_not_hold_brings_nobody() {
    let own = applicant(100, 100);
    let partners = Partners {
        fingerprint: Some(0),
        near: vec![(applicant(1, 1), 0), (applicant(2, 2), 0)],
        network: vec![applicant(3, 3)],
        ..Partners::default()
    };
    assert_eq!(members(&group(own, &partners)), 3);
}

fn open(id: u128, created_at: i64, member_count: usize) -> OpenCluster {
    OpenCluster {
        created_at,
        id: Uuid::from_u128(id),
        member_count,
    }
}

#[test]
fn the_oldest_cluster_absorbs_the_others_within_the_cap() {
    let placement = place(&[open(2, 20, 200), open(1, 10, 300)], 1);
    assert_eq!(
        placement.merge,
        Some((Uuid::from_u128(1), vec![Uuid::from_u128(2)]))
    );
    // The merged cluster is full, so the newcomer opens one.
    assert!(placement.join.is_empty());
    assert_eq!(placement.create, vec![vec![0]]);
}

#[test]
fn clusters_that_would_exceed_the_cap_stay_and_the_oldest_with_room_takes_newcomers() {
    let placement = place(&[open(1, 10, 500), open(2, 20, 499)], 2);
    assert_eq!(placement.merge, None);
    assert_eq!(
        placement.join,
        BTreeMap::from([(Uuid::from_u128(2), vec![0])])
    );
    assert_eq!(placement.create, vec![vec![1]]);
}

#[test]
fn a_large_repeated_group_computes_one_distance_per_distinct_print() {
    let own = applicant(10_001, 10_001);
    let partners = Partners {
        fingerprint: Some(0),
        near: others(1..10_001)
            .into_iter()
            .map(|member| (member, 7))
            .collect(),
        ..Partners::default()
    };
    let nearest = nearest_distances(0, &partners.near);
    assert_eq!(nearest, HashMap::from([(0, 3), (7, 0)]));
    let group = group(own, &partners).unwrap();
    assert_eq!(group.len(), 10_001);
    assert_eq!(group[0].similarity, Some(61));
    assert!(
        group[1..]
            .iter()
            .all(|member| member.similarity == Some(64))
    );
}

proptest! {
    #[test]
    fn nearest_distances_match_the_pairwise_reference(
        own in any::<u64>(),
        flips in prop::collection::vec(prop::collection::btree_set(0_u32..64, 0..=3), 1..32),
    ) {
        let near: Vec<_> = flips.iter().enumerate().map(|(index, bits)| {
            let id = index as u128 + 1;
            let print = bits.iter().fold(own, |value, bit| value ^ (1 << bit));
            (applicant(id, id), print)
        }).collect();
        let nearest = nearest_distances(own, &near);
        let prints: Vec<_> = std::iter::once(own).chain(near.iter().map(|(_, print)| *print)).collect();
        for (index, print) in prints.iter().enumerate() {
            let expected = prints.iter().enumerate()
                .filter(|(other, _)| index != *other)
                .map(|(_, other)| hamming(*print, *other))
                .min().unwrap();
            prop_assert_eq!(nearest[print], expected);
        }
    }

    /// A pair within the distance, from three candidates, forms one group; a pair further
    /// apart with no other edge never does.
    #[test]
    fn three_candidates_group_exactly_within_the_distance(
        print in any::<u64>(),
        first in prop::collection::btree_set(0_u32..64, 0..=8),
        second in prop::collection::btree_set(0_u32..64, 0..=8),
    ) {
        let flip = |bits: &BTreeSet<u32>| bits.iter().fold(print, |v, bit| v ^ (1 << bit));
        let near: Vec<(Applicant, u64)> = [(1, flip(&first)), (2, flip(&second))]
            .into_iter()
            .filter(|(_, other)| is_near_duplicate(print, *other))
            .map(|(n, other)| (applicant(n, n), other))
            .collect();
        let found = near.len();
        let partners = Partners { fingerprint: Some(print), near, ..Partners::default() };
        let group = group(applicant(100, 100), &partners);
        prop_assert_eq!(members(&group), if found == 2 { 3 } else { 0 });
    }

    #[test]
    fn every_newcomer_is_placed_once_and_no_cluster_passes_the_cap(
        counts in prop::collection::vec(0_usize..=500, 0..5),
        newcomers in 0_usize..1200,
    ) {
        let clusters: Vec<OpenCluster> = counts
            .iter()
            .enumerate()
            .map(|(n, count)| open(n as u128 + 1, n as i64, *count))
            .collect();
        let placement = place(&clusters, newcomers);
        let mut placed: Vec<usize> = placement
            .join
            .values()
            .chain(&placement.create)
            .flatten()
            .copied()
            .collect();
        placed.sort_unstable();
        prop_assert_eq!(placed, (0..newcomers).collect::<Vec<_>>());
        for (id, joining) in &placement.join {
            let held = match &placement.merge {
                Some((target, _)) if target == id => counts.iter().sum(),
                _ => clusters.iter().find(|c| c.id == *id).unwrap().member_count,
            };
            prop_assert!(held + joining.len() <= CLUSTER_MAX_MEMBERS);
        }
        prop_assert!(placement.create.iter().all(|c| c.len() <= CLUSTER_MAX_MEMBERS));
        prop_assert_eq!(place(&clusters, newcomers), placement);
    }
}
