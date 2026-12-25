//! The properties of the fusion and of the filters of the reference searcher (talent pool search
//! spec §6.8). The parity test holds the SQL to the same reference.

use ats_diff_oracle::talent_search::{
    Candidate, DesiredPay, Filters, Found, PayCeiling, Profile, fuse, passes, sort,
};
use proptest::prelude::*;
use uuid::Uuid;

type Ranks = (Option<u32>, Option<u32>);

fn rank() -> impl Strategy<Value = Option<u32>> {
    prop::option::of(1u32..=200)
}

fn ordered(ranks: &[Ranks]) -> Vec<Found> {
    let mut found: Vec<Found> = (0u128..)
        .zip(ranks)
        .map(|(i, &(semantic_rank, text_rank))| {
            let (k1, k2) = fuse(semantic_rank, text_rank);
            Found {
                id: Uuid::from_u128(i),
                k1,
                k2,
                semantic_rank,
                distance: None,
                text_rank,
            }
        })
        .collect();
    sort(&mut found);
    found
}

fn at(found: &[Found], i: usize) -> usize {
    let id = Uuid::from_u128(i as u128);
    found.iter().position(|f| f.id == id).expect("listed")
}

fn candidate(pay: Option<DesiredPay>, contracts: Vec<String>) -> Candidate {
    Candidate {
        id: Uuid::nil(),
        anonymized: false,
        erasure_scheduled: false,
        ledger: Vec::new(),
        desired_pay: pay,
        desired_contract_types: contracts,
        profile: Some(Profile {
            talent_pool_grant: Uuid::nil(),
            ai_scoring_grant: Uuid::nil(),
            skill_keys: Vec::new(),
            experience_months: 12,
            country_code: None,
            point: None,
            embedding: None,
            text_score: None,
        }),
    }
}

fn contracts() -> impl Strategy<Value = Vec<String>> {
    prop::sample::subsequence(vec!["a", "b", "c"], 0..=3)
        .prop_map(|kinds| kinds.into_iter().map(str::to_owned).collect())
}

fn periods() -> impl Strategy<Value = i64> {
    prop::sample::select(vec![1i64, 12, 52, 260, 2080])
}

proptest! {
    /// A better rank in one branch, or a match in one more, never lowers the score and never
    /// moves a candidate below one it was above.
    #[test]
    fn a_better_rank_never_moves_a_candidate_down(
        mut ranks in prop::collection::vec((rank(), rank()), 1..20),
        which in any::<prop::sample::Index>(),
        better in 1u32..=200,
        semantic in any::<bool>(),
    ) {
        let i = which.index(ranks.len());
        let before = ordered(&ranks);
        let slot = if semantic { &mut ranks[i].0 } else { &mut ranks[i].1 };
        *slot = Some(slot.map_or(better, |old| old.min(better)));
        let after = ordered(&ranks);

        prop_assert!(after[at(&after, i)].k1 >= before[at(&before, i)].k1);
        for other in (0..ranks.len()).filter(|o| *o != i) {
            if at(&before, i) < at(&before, other) {
                prop_assert!(at(&after, i) < at(&after, other));
            }
        }
    }

    /// An unstated preference always passes; a stated mismatch never does.
    #[test]
    fn only_a_stated_mismatch_hides_a_candidate(
        (max_cents, min_cents) in (0i64..1_000_000, 0i64..1_000_000),
        (ceiling_periods, stated_periods) in (periods(), periods()),
        currency in prop::sample::select(vec!["USD", "BRL"]),
        wanted in contracts(),
        held in contracts(),
    ) {
        let filters = Filters {
            pay: Some(PayCeiling {
                max_cents,
                currency: "USD".to_owned(),
                periods_per_year: ceiling_periods,
            }),
            contract_types: wanted.clone(),
            ..Filters::default()
        };
        prop_assert!(passes(&candidate(None, Vec::new()), &filters));

        let pay = DesiredPay {
            min_cents,
            currency: currency.to_owned(),
            periods_per_year: stated_periods,
        };
        let pay_fits =
            currency == "USD" && min_cents * stated_periods <= max_cents * ceiling_periods;
        let contract_fits =
            wanted.is_empty() || held.is_empty() || held.iter().any(|k| wanted.contains(k));
        prop_assert_eq!(passes(&candidate(Some(pay), held), &filters), pay_fits && contract_fits);
    }
}
