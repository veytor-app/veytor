//! The booking link token (interview scheduling spec §7.5, ADR 0023 A5). The vectors were
//! computed with another HMAC implementation.

use ats_core::ids::SchedulingLinkId;
use ats_core::scheduling::booking::link::{LinkToken, SchedulingLinkKey};
use proptest::prelude::*;
use uuid::Uuid;

fn link(id: &str, link_version: i32) -> LinkToken {
    LinkToken {
        link_id: SchedulingLinkId::from_uuid(id.parse().unwrap()),
        link_version,
    }
}

#[test]
fn the_tokens_match_the_vectors() {
    let repeated = SchedulingLinkKey::new([0x42; 32]);
    let counting = SchedulingLinkKey::new(std::array::from_fn(|i| u8::try_from(i).unwrap()));
    for (key, named, token) in [
        (
            &repeated,
            link("00112233-4455-6677-8899-aabbccddeeff", 1),
            "ABEiM0RVZneImaq7zN3u_wAAAAGrjEGAsz7sGODfag6skEh9yE9KsY9D9YCjBIJR10SvwQ",
        ),
        (
            &counting,
            link("ffffffff-ffff-4fff-bfff-ffffffffffff", 0x0102_0304),
            "________T_-__________wECAwR4TnoeW3q6c7O5cnhuTz6E9ohW1WBwsVm6NyKkDKB5dw",
        ),
    ] {
        assert_eq!(named.token(key), token);
        assert_eq!(LinkToken::verify(key, token), Some(named));
    }
}

#[test]
fn the_key_is_32_bytes_of_base64url_and_never_shown() {
    let text = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI";
    let key = SchedulingLinkKey::parse(text).unwrap();
    assert_eq!(format!("{key:?}"), "SchedulingLinkKey([redacted])");
    for wrong in ["", "QkJC", &format!("{text}="), &format!("{text}QkI")] {
        let error = SchedulingLinkKey::parse(wrong).unwrap_err();
        assert!(!error.to_string().contains("QkJC"));
    }
}

proptest! {
    #[test]
    fn a_token_with_any_character_changed_is_refused(
        id in any::<u128>(),
        version in any::<i32>(),
        key in any::<[u8; 32]>(),
        at in 0..70_usize,
        by in "[A-Za-z0-9_-]",
    ) {
        let key = SchedulingLinkKey::new(key);
        let named = LinkToken {
            link_id: SchedulingLinkId::from_uuid(Uuid::from_u128(id)),
            link_version: version,
        };
        let token = named.token(&key);
        prop_assert_eq!(LinkToken::verify(&key, &token), Some(named));
        let mut changed = token.clone();
        changed.replace_range(at..=at, &by);
        prop_assume!(changed != token);
        prop_assert_eq!(LinkToken::verify(&key, &changed), None);
    }

    #[test]
    fn another_key_and_arbitrary_text_are_refused(text in ".{0,100}", version in any::<i32>()) {
        let key = SchedulingLinkKey::new([1; 32]);
        prop_assert_eq!(LinkToken::verify(&key, &text), None);
        let other = link("00112233-4455-6677-8899-aabbccddeeff", version)
            .token(&SchedulingLinkKey::new([2; 32]));
        prop_assert_eq!(LinkToken::verify(&key, &other), None);
    }
}

#[test]
fn macs_are_never_compared_with_an_equality_operator() {
    for source in [
        include_str!("../src/scheduling/booking/link.rs"),
        include_str!("../src/scheduling/booking/access.rs"),
    ] {
        assert!(source.lines().all(|line| {
            let code = line.split("//").next().unwrap_or_default();
            let compares = code.contains("==") || code.contains("!=");
            // The one comparison is of the tag's length.
            !(compares && (code.contains("mac") || code.contains("tag")))
                || code.contains("tag.len() != MAC_BYTES")
        }));
    }
}
