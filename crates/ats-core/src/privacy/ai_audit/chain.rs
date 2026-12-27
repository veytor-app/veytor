//! The canonical encoding of a chained row and the chain check (ADR 0004 §4, §5).
//!
//! **Encoding `talvoro.ai-audit.v1`** (chain version 1): the 19 bytes of the domain tag
//! `talvoro.ai-audit.v1`, then every column of the row except `prev_hash` and `row_hash`, in the
//! order of [`ChainRow`]'s fields, each as a 4-byte big-endian length followed by its bytes:
//! UUIDs as their 16 bytes, the timestamp as 8-byte big-endian microseconds since the Unix epoch,
//! integers as 8-byte big-endian two's complement, text as UTF-8, `weights` as its stored bytes,
//! and the two digests as their 32 bytes. `row_hash = SHA-256(prev_hash ‖ encoding)`.
//!
//! **Encoding `talvoro.ai-audit.v2`** (chain version 2, ADR 0016 A6): the tag
//! `talvoro.ai-audit.v2`, then the same fields in the same order and framing, except that the
//! usage record ID, which is optional, is preceded by a one-byte presence field: `1` followed by
//! the ID's field, or `0` with no ID field. New rows use version 2; version 1 rows keep their
//! bytes and hashes.
//!
//! A new column means a new version and a new tag; [`ChainRow::chain_version`] says which
//! encoding a row uses. The committed test vectors
//! (`crates/ats-core/tests/fixtures/ai-audit-chain-v1.json` and `-v2.json`) pin both.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// The chain version of new rows.
pub const CHAIN_VERSION: i32 = 2;

/// The domain tag of chain version 1.
pub const DOMAIN_TAG_V1: &[u8] = b"talvoro.ai-audit.v1";

/// The domain tag of chain version 2.
pub const DOMAIN_TAG_V2: &[u8] = b"talvoro.ai-audit.v2";

/// The `prev_hash` of an organization's first row, and the `row_hash` of a new head.
pub const GENESIS_HASH: [u8; 32] = [0; 32];

/// One chained row as stored, in encoding order (`prev_hash` and `row_hash` last, outside the
/// encoding). Holds no personal data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainRow {
    pub id: Uuid,
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
    pub purpose: String,
    pub consent_id: Uuid,
    pub feature: String,
    pub llm_purpose: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub weights: String,
    pub input_digest: [u8; 32],
    pub payload_digest: [u8; 32],
    /// `None` only on a version 2 row of a result no candidate provider request produced.
    pub usage_record_id: Option<Uuid>,
    pub request_id: String,
    /// Microseconds since the Unix epoch.
    pub occurred_at_micros: i64,
    pub chain_version: i32,
    pub chain_seq: i64,
    pub prev_hash: [u8; 32],
    pub row_hash: [u8; 32],
}

fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    let length = u32::try_from(bytes.len()).expect("a field shorter than 4 GiB");
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(bytes);
}

impl ChainRow {
    /// The canonical encoding of this row in version 1, whatever its `chain_version` says.
    pub fn encode_v1(&self) -> Vec<u8> {
        self.encode_fields(DOMAIN_TAG_V1, |out| {
            field(
                out,
                self.usage_record_id
                    .as_ref()
                    .map_or(&[], |id| id.as_bytes()),
            );
        })
    }

    /// The canonical encoding of this row in version 2, whatever its `chain_version` says.
    pub fn encode_v2(&self) -> Vec<u8> {
        self.encode_fields(DOMAIN_TAG_V2, |out| match &self.usage_record_id {
            Some(id) => {
                field(out, &[1]);
                field(out, id.as_bytes());
            }
            None => field(out, &[0]),
        })
    }

    /// The fields every version shares, with `usage` writing the usage record's.
    fn encode_fields(&self, tag: &[u8], usage: impl Fn(&mut Vec<u8>)) -> Vec<u8> {
        let mut out = Vec::with_capacity(512 + self.weights.len());
        out.extend_from_slice(tag);
        field(&mut out, self.id.as_bytes());
        field(&mut out, self.organization_id.as_bytes());
        field(&mut out, self.business_unit_id.as_bytes());
        field(&mut out, self.candidate_id.as_bytes());
        field(&mut out, self.purpose.as_bytes());
        field(&mut out, self.consent_id.as_bytes());
        field(&mut out, self.feature.as_bytes());
        field(&mut out, self.llm_purpose.as_bytes());
        field(&mut out, self.provider.as_bytes());
        field(&mut out, self.model.as_bytes());
        field(&mut out, self.prompt_version.as_bytes());
        field(&mut out, self.weights.as_bytes());
        field(&mut out, &self.input_digest);
        field(&mut out, &self.payload_digest);
        usage(&mut out);
        field(&mut out, self.request_id.as_bytes());
        field(&mut out, &self.occurred_at_micros.to_be_bytes());
        field(&mut out, &i64::from(self.chain_version).to_be_bytes());
        field(&mut out, &self.chain_seq.to_be_bytes());
        out
    }

    /// The canonical encoding of this row's `chain_version`, or `None` for a version this build
    /// does not know, or for a version 1 row without a usage record, which version 1 cannot hold.
    pub fn encode(&self) -> Option<Vec<u8>> {
        match self.chain_version {
            1 if self.usage_record_id.is_some() => Some(self.encode_v1()),
            2 => Some(self.encode_v2()),
            _ => None,
        }
    }

    /// `SHA-256(prev_hash ‖ encoding)`, or `None` for an unknown version.
    pub fn compute_hash(&self) -> Option<[u8; 32]> {
        self.encode()
            .map(|encoding| row_hash(&self.prev_hash, &encoding))
    }
}

/// `SHA-256(prev_hash ‖ encoding)`.
pub fn row_hash(prev_hash: &[u8; 32], encoding: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash);
    hasher.update(encoding);
    hasher.finalize().into()
}

/// `HMAC-SHA-256(salt, message)`: the input and payload digests.
pub fn keyed_digest(salt: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(salt).expect("HMAC takes a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// The domain tag of the canonical form of a call's inputs.
pub const INPUTS_TAG_V1: &[u8] = b"talvoro.ai-inputs.v1";

/// The canonical form of a call's inputs, in call order: the 20 bytes of the tag
/// `talvoro.ai-inputs.v1`, then each input's label and text, each as a 4-byte big-endian length
/// followed by its UTF-8 bytes. The input digest is `HMAC-SHA-256(salt, canonical inputs)`.
pub fn canonical_inputs<'a>(inputs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<u8> {
    let mut out = INPUTS_TAG_V1.to_vec();
    for (label, text) in inputs {
        field(&mut out, label.as_bytes());
        field(&mut out, text.as_bytes());
    }
    out
}

/// Why a chain does not verify (spec §7.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrokenReason {
    /// A row's `chain_seq` is not the previous one plus 1; reported at the first row after the
    /// gap.
    SequenceGap,
    /// A row's `prev_hash` is not the previous row's `row_hash`.
    PrevHashMismatch,
    /// A row's `row_hash` does not match its recomputed hash.
    RowHashMismatch,
    /// A payload's digest does not match the row's `payload_digest`.
    PayloadMismatch,
    /// A row has no payload, and its candidate is not anonymized.
    PayloadMissing,
    /// The last row is not the head; no entry is named.
    HeadMismatch,
}

impl BrokenReason {
    pub const ALL: [Self; 6] = [
        Self::SequenceGap,
        Self::PrevHashMismatch,
        Self::RowHashMismatch,
        Self::PayloadMismatch,
        Self::PayloadMissing,
        Self::HeadMismatch,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SequenceGap => "sequence_gap",
            Self::PrevHashMismatch => "prev_hash_mismatch",
            Self::RowHashMismatch => "row_hash_mismatch",
            Self::PayloadMismatch => "payload_mismatch",
            Self::PayloadMissing => "payload_missing",
            Self::HeadMismatch => "head_mismatch",
        }
    }
}

/// What verification knows about a row's payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadState {
    /// The payload exists: its outcome bytes and salt.
    Present { outcome: String, salt: Vec<u8> },
    /// No payload, and the candidate is anonymized: erased.
    Erased,
    /// No payload, and the candidate is not anonymized.
    Missing,
}

/// The head of a chain: its last link. `(0, GENESIS_HASH)` for an empty chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainHead {
    pub chain_seq: i64,
    pub row_hash: [u8; 32],
}

impl ChainHead {
    pub const EMPTY: Self = Self {
        chain_seq: 0,
        row_hash: GENESIS_HASH,
    };
}

/// Verification of one chain, fed its rows in `chain_seq` order a batch at a time, so memory
/// stays flat. It never reads `input_digest` except as bytes of the row's encoding: the inputs
/// are not stored, so there is nothing to check it against (decision B3).
#[derive(Debug, Clone)]
pub struct ChainCheck {
    previous: ChainHead,
    entries: u64,
    erased_entries: u64,
    broken: Option<(Option<Uuid>, BrokenReason)>,
}

impl Default for ChainCheck {
    fn default() -> Self {
        Self {
            previous: ChainHead::EMPTY,
            entries: 0,
            erased_entries: 0,
            broken: None,
        }
    }
}

/// The result of a verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainReport {
    pub verified: bool,
    /// Every chained row of the organization.
    pub entries: u64,
    /// Rows whose payload was erased with their candidate.
    pub erased_entries: u64,
    /// The stored head.
    pub head: ChainHead,
    /// The first broken row, absent for `head_mismatch`.
    pub first_broken_entry_id: Option<Uuid>,
    pub broken_reason: Option<BrokenReason>,
}

impl ChainCheck {
    /// Checks the next row. After the first break, rows are only counted.
    pub fn push(&mut self, row: &ChainRow, payload: &PayloadState) {
        self.entries += 1;
        if *payload == PayloadState::Erased {
            self.erased_entries += 1;
        }
        if self.broken.is_none()
            && let Some(reason) = self.problem(row, payload)
        {
            self.broken = Some((Some(row.id), reason));
        }
        self.previous = ChainHead {
            chain_seq: row.chain_seq,
            row_hash: row.row_hash,
        };
    }

    fn problem(&self, row: &ChainRow, payload: &PayloadState) -> Option<BrokenReason> {
        if Some(row.chain_seq) != self.previous.chain_seq.checked_add(1) {
            return Some(BrokenReason::SequenceGap);
        }
        if row.prev_hash != self.previous.row_hash {
            return Some(BrokenReason::PrevHashMismatch);
        }
        if row.compute_hash() != Some(row.row_hash) {
            return Some(BrokenReason::RowHashMismatch);
        }
        match payload {
            PayloadState::Present { outcome, salt } => (keyed_digest(salt, outcome.as_bytes())
                != row.payload_digest)
                .then_some(BrokenReason::PayloadMismatch),
            PayloadState::Erased => None,
            PayloadState::Missing => Some(BrokenReason::PayloadMissing),
        }
    }

    /// The last row checked, for the next batch's query.
    pub fn last_seq(&self) -> i64 {
        self.previous.chain_seq
    }

    /// Ends the check against the stored head (`None`: the organization has none).
    pub fn finish(self, head: Option<ChainHead>) -> ChainReport {
        let head = head.unwrap_or(ChainHead::EMPTY);
        let broken = self
            .broken
            .or_else(|| (self.previous != head).then_some((None, BrokenReason::HeadMismatch)));
        ChainReport {
            verified: broken.is_none(),
            entries: self.entries,
            erased_entries: self.erased_entries,
            head,
            first_broken_entry_id: broken.and_then(|(id, _)| id),
            broken_reason: broken.map(|(_, reason)| reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn row(seq: i64, prev: [u8; 32], outcome: &str, salt: &[u8]) -> ChainRow {
        let mut row = ChainRow {
            id: Uuid::from_u128(u128::try_from(seq).unwrap()),
            organization_id: Uuid::from_u128(1),
            business_unit_id: Uuid::from_u128(2),
            candidate_id: Uuid::from_u128(3),
            purpose: "ai_scoring".to_owned(),
            consent_id: Uuid::from_u128(4),
            feature: "test.score".to_owned(),
            llm_purpose: "test.score".to_owned(),
            provider: "fake".to_owned(),
            model: "fake-model".to_owned(),
            prompt_version: "1".to_owned(),
            weights: r#"{"criteria":[]}"#.to_owned(),
            input_digest: [7; 32],
            payload_digest: keyed_digest(salt, outcome.as_bytes()),
            usage_record_id: Some(Uuid::from_u128(5)),
            request_id: String::new(),
            occurred_at_micros: 1_800_000_000_000_000 + seq,
            chain_version: CHAIN_VERSION,
            chain_seq: seq,
            prev_hash: prev,
            row_hash: [0; 32],
        };
        row.row_hash = row.compute_hash().unwrap();
        row
    }

    fn chain(len: i64) -> Vec<(ChainRow, PayloadState)> {
        let mut prev = GENESIS_HASH;
        (1..=len)
            .map(|seq| {
                let r = row(seq, prev, "{\"score\":1}", &[9; 32]);
                prev = r.row_hash;
                let payload = PayloadState::Present {
                    outcome: "{\"score\":1}".to_owned(),
                    salt: vec![9; 32],
                };
                (r, payload)
            })
            .collect()
    }

    fn check(rows: &[(ChainRow, PayloadState)], head: Option<ChainHead>) -> ChainReport {
        let mut check = ChainCheck::default();
        for (row, payload) in rows {
            check.push(row, payload);
        }
        check.finish(head)
    }

    fn head_of(rows: &[(ChainRow, PayloadState)]) -> Option<ChainHead> {
        rows.last().map(|(row, _)| ChainHead {
            chain_seq: row.chain_seq,
            row_hash: row.row_hash,
        })
    }

    #[test]
    fn an_intact_chain_verifies_and_an_empty_one_too() {
        let rows = chain(4);
        let report = check(&rows, head_of(&rows));
        assert!(report.verified, "{report:?}");
        assert_eq!((report.entries, report.erased_entries), (4, 0));
        assert!(check(&[], None).verified);
        assert_eq!(
            check(&[], head_of(&rows)).broken_reason,
            Some(BrokenReason::HeadMismatch)
        );
    }

    #[test]
    fn each_break_is_reported_at_its_row() {
        let rows = chain(5);
        let head = head_of(&rows);

        let mut gap = rows.clone();
        gap.remove(2);
        let report = check(&gap, head);
        assert_eq!(report.broken_reason, Some(BrokenReason::SequenceGap));
        assert_eq!(report.first_broken_entry_id, Some(rows[3].0.id));

        let truncated = &rows[..4];
        let report = check(truncated, head);
        assert_eq!(report.broken_reason, Some(BrokenReason::HeadMismatch));
        assert_eq!(report.first_broken_entry_id, None);

        let mut changed = rows.clone();
        changed[1].0.model = "other".to_owned();
        let report = check(&changed, head);
        assert_eq!(report.broken_reason, Some(BrokenReason::RowHashMismatch));
        assert_eq!(report.first_broken_entry_id, Some(rows[1].0.id));

        let mut relinked = rows.clone();
        relinked[2].0.prev_hash = [1; 32];
        assert_eq!(
            check(&relinked, head).broken_reason,
            Some(BrokenReason::PrevHashMismatch)
        );

        let mut payload = rows.clone();
        payload[0].1 = PayloadState::Present {
            outcome: "{\"score\":2}".to_owned(),
            salt: vec![9; 32],
        };
        assert_eq!(
            check(&payload, head).broken_reason,
            Some(BrokenReason::PayloadMismatch)
        );

        let mut missing = rows.clone();
        missing[4].1 = PayloadState::Missing;
        assert_eq!(
            check(&missing, head).broken_reason,
            Some(BrokenReason::PayloadMissing)
        );

        let mut erased = rows.clone();
        erased[4].1 = PayloadState::Erased;
        let report = check(&erased, head);
        assert!(report.verified);
        assert_eq!(report.erased_entries, 1);
    }

    #[test]
    fn reasons_have_unique_names() {
        let names: std::collections::BTreeSet<_> =
            BrokenReason::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(names.len(), BrokenReason::ALL.len());
    }

    proptest! {
        /// Flipping any byte of a row's encoded fields breaks verification at that row or later,
        /// never earlier, and never leaves the chain verified.
        #[test]
        fn any_changed_byte_is_detected(len in 1i64..6, at in 0usize..6, byte in 0usize..512, bit in 0u8..8) {
            let rows = chain(len);
            let head = head_of(&rows);
            let at = at % rows.len();
            let mut changed = rows.clone();
            let target = &mut changed[at].0;
            let mut weights = target.weights.clone().into_bytes();
            let mut digest = target.input_digest;
            // Spread the flip over a text field and a digest, which verification only hashes.
            if byte % 2 == 0 {
                let i = byte % weights.len();
                weights[i] ^= 1 << bit.min(6);
                target.weights = String::from_utf8_lossy(&weights).into_owned();
            } else {
                digest[byte % 32] ^= 1 << bit;
                target.input_digest = digest;
            }
            prop_assume!(changed[at].0 != rows[at].0);
            let report = check(&changed, head);
            prop_assert!(!report.verified);
            prop_assert_eq!(report.broken_reason, Some(BrokenReason::RowHashMismatch));
            prop_assert_eq!(report.first_broken_entry_id, Some(rows[at].0.id));
        }

        /// Distinct inputs never share a canonical form.
        #[test]
        fn canonical_inputs_are_unambiguous(a in "[a-z]{0,4}", b in "[a-z]{0,4}", c in "[a-z]{0,4}", d in "[a-z]{0,4}") {
            let one = canonical_inputs([(a.as_str(), b.as_str())]);
            let two = canonical_inputs([(c.as_str(), d.as_str())]);
            prop_assert_eq!(one == two, a == c && b == d);
        }
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_row_hash_and_the_keyed_digest_are_fixed() {
        assert_eq!(
            hex::encode(row_hash(&[1; 32], b"encoding")),
            "a05577014fcefb7394d62337873702df88be80c46c1cffb8818a2b2039d963cb"
        );
        assert_eq!(
            hex::encode(keyed_digest(&[9; 32], b"message")),
            "5bde4dbf79de4ab026aa93798b9a4d33181c8b8fd6fa6f0a3aac177b3549de2a"
        );
    }
}
