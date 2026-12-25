//! Test vectors of the offer credentials (ADR 0015 A3, A7), computed apart from the code under
//! test: key bytes 0 to 31, link version 3, a phone digest of `0xaa`, a binding of `0xbb`.

use ats_core::ids::{CandidateId, IdentityChallengeId, JobOfferId};
use ats_core::offers::links::{OfferLink, OfferLinkKey, PhoneEntry, PhoneProof};
use uuid::Uuid;

const LINK: &str = "ERERERERQRGBEREREREREQAAAAMzsW7FfBMdPEjOKl4WD4uS_5r4lUSr82GCpbN8jrlhmw";
const ENTRY: &str = "ERERERERQRGBEREREREREQAAAAOqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqvG5Ga8QisGDph3eCvwU1T1m_POQew7eL2p_X6tO_Xmr";
const PROOF: &str = "ERERERERQRGBEREREREREQAAAAMiIiIiIiJCIoIiIiIiIiIiu7u7u7u7u7u7u7u7u7u7u7u7u7u7u7u7u7u7u7u7u7uqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqjMzMzMzM0MzgzMzMzMzMzMABkdP0VEEAH27KC-DbCLsB5DjT0c9Kv9aFtMChXBPyBXqXGmAHOh0";

fn key() -> OfferLinkKey {
    OfferLinkKey::new(std::array::from_fn(|i| u8::try_from(i).unwrap()))
}

fn offer_id() -> JobOfferId {
    JobOfferId::from_uuid(Uuid::from_u128(0x11111111_1111_4111_8111_111111111111))
}

fn link() -> OfferLink {
    OfferLink {
        offer_id: offer_id(),
        link_version: 3,
    }
}

fn entry() -> PhoneEntry {
    PhoneEntry {
        offer_id: offer_id(),
        link_version: 3,
        phone_digest: [0xaa; 32],
    }
}

fn proof() -> PhoneProof {
    PhoneProof {
        offer_id: offer_id(),
        link_version: 3,
        candidate_id: CandidateId::from_uuid(Uuid::from_u128(
            0x22222222_2222_4222_8222_222222222222,
        )),
        contact_binding: [0xbb; 32],
        phone_digest: [0xaa; 32],
        challenge_id: IdentityChallengeId::from_uuid(Uuid::from_u128(
            0x33333333_3333_4333_8333_333333333333,
        )),
        issued_at_micros: 1_767_258_000_000_000,
    }
}

#[test]
fn each_credential_matches_its_vector_and_reads_back() {
    let key = key();
    assert_eq!(link().token(&key), LINK);
    assert_eq!(entry().token(&key), ENTRY);
    assert_eq!(proof().token(&key), PROOF);
    assert!(OfferLink::verify(&key, LINK) == Some(link()));
    assert!(PhoneEntry::verify(&key, ENTRY) == Some(entry()));
    assert!(PhoneProof::verify(&key, PROOF) == Some(proof()));
}

#[test]
fn a_changed_character_or_another_key_is_refused() {
    let other = OfferLinkKey::new([9; 32]);
    assert!(OfferLink::verify(&other, LINK).is_none());
    assert!(PhoneEntry::verify(&other, ENTRY).is_none());
    assert!(PhoneProof::verify(&other, PROOF).is_none());

    let key = key();
    for (index, character) in LINK.char_indices() {
        let replacement = if character == 'A' { "B" } else { "A" };
        let mut changed = LINK.to_owned();
        changed.replace_range(index..=index, replacement);
        assert!(OfferLink::verify(&key, &changed).is_none(), "{index}");
    }
    for malformed in ["", "not base64!", &LINK[1..], &"A".repeat(10_000)] {
        assert!(OfferLink::verify(&key, malformed).is_none());
    }
}

#[test]
fn a_credential_of_one_use_is_refused_by_every_other() {
    let key = key();
    for token in [ENTRY, PROOF] {
        assert!(OfferLink::verify(&key, token).is_none());
    }
    for token in [LINK, PROOF] {
        assert!(PhoneEntry::verify(&key, token).is_none());
    }
    for token in [LINK, ENTRY] {
        assert!(PhoneProof::verify(&key, token).is_none());
    }
}

#[test]
fn the_key_is_never_printed() {
    assert_eq!(format!("{:?}", key()), "OfferLinkKey([redacted])");
}
