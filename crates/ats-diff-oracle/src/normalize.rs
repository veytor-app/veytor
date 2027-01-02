//! The normalizer of the edition parity transcript (spec §9.3).
//!
//! It replaces exactly what differs between two correct runs, and nothing else:
//!
//! - **IDs**: every UUID, wherever it appears (a JSON value or key, a path, a Problem Details
//!   `instance`, a command's output), becomes `<id-N>`, numbered by first appearance. The same
//!   ID always gets the same number, so the transcript still shows which response refers to
//!   which resource.
//! - **Timestamps**: a JSON string that is an RFC 3339 timestamp becomes `<timestamp>`.
//! - **Cookies**: the value of the session cookie and of the portal session cookie in
//!   `Set-Cookie` becomes `<cookie>`; its attributes stay.
//! - **API keys**: a JSON string that is an API key (`tlv_…`) becomes `<api-key>`.
//! - **Recipient tags**: an offer's `recipient.tag`, and the `recipient_tag` an approval sends
//!   back, is a MAC over the offer's ID and becomes `<recipient-tag>`.
//! - **Webhook secrets**: a JSON string that is a signing secret (`whsec_…`) becomes
//!   `<webhook-secret>`.
//! - **Access versions**: a user's `access_version` is a digest over unit IDs and becomes
//!   `<access-version>`; `null` stays.
//! - **Referral codes**: the random code after `?ref=` of a link's URL becomes `<referral-code>`.
//! - **The edition**: the `edition` field of `Me` and the public edition response becomes `<edition>`. The `edition` of
//!   a role in `GET /v1/roles` is the same in both builds and stays.
//!   The `edition` of `GET /v1/license` reads as `community`, its `active_modules` and `Me`'s
//!   `enterprise_modules` as empty, so a licensed run reproduces the same transcript.
//! - **The license**: `build`, `state`, `license`, and `rejected_keys` of `GET /v1/license`.
//!
//! The fallback runs ([`Editions::Keep`], enterprise license spec §10) leave the edition and the
//! modules as the server answered them.
//!
//! The one step a licensed server answers differently is not normalized here: the licensed run
//! cuts its section from the normalized transcript (see the crate docs), so the IDs that follow
//! keep their numbers.

use std::collections::HashMap;

use serde_json::Value;

/// The name of the session cookie.
const SESSION_COOKIE: &str = "__Host-veytor_session";
/// The name of the privacy portal's session cookie.
const PORTAL_COOKIE: &str = "__Host-veytor_portal";

/// What a normalizer does with the edition and the modules a server reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Editions {
    /// Replaced, so a licensed Enterprise run and a Community run read the same.
    #[default]
    Normalize,
    /// Left as answered. `public_as_community` still rewrites the install-wide
    /// `GET /v1/edition`, for a run whose install holds another organization's valid license.
    Keep { public_as_community: bool },
}

/// Replaces IDs, timestamps, cookies, API keys, webhook secrets, and the reported edition. One normalizer is used
/// for a whole transcript, so ID numbers are consistent across it.
#[derive(Debug, Default)]
pub struct Normalizer {
    ids: HashMap<String, usize>,
    editions: Editions,
}

impl Normalizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_editions(editions: Editions) -> Self {
        Self {
            editions,
            ..Self::default()
        }
    }

    /// Text with every UUID replaced by its `<id-N>`.
    pub fn text(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some((start, uuid)) = find_uuid(rest) {
            out.push_str(&rest[..start]);
            let key = uuid.to_ascii_lowercase();
            let next = self.ids.len() + 1;
            let n = *self.ids.entry(key).or_insert(next);
            out.push_str(&format!("<id-{n}>"));
            rest = &rest[start + uuid.len()..];
        }
        out.push_str(rest);
        out
    }

    /// A response or request body. The edition reported by `Me` or the public edition
    /// endpoint is replaced.
    pub fn body(&mut self, body: &Value) -> Value {
        let mut body = body.clone();
        // Before the IDs are numbered, so a license's own ID takes no number.
        // The license status names the build and its license (enterprise license spec §10).
        if let Value::Object(object) = &mut body
            && object.contains_key("build")
            && object.contains_key("state")
        {
            if self.editions == Editions::Normalize {
                if let Some(edition) = object.get_mut("edition") {
                    *edition = Value::String("community".to_owned());
                }
                if let Some(modules) = object.get_mut("active_modules") {
                    *modules = Value::Array(Vec::new());
                }
            }
            for field in ["build", "state", "license", "rejected_keys"] {
                if let Some(value) = object.get_mut(field) {
                    *value = Value::String(format!("<{field}>"));
                }
            }
        }
        let mut normalized = self.value(&body);
        // The webhook verify token is random and shown once.
        if let Some(token) = normalized.get_mut("verify_token")
            && token.as_str().is_some_and(|token| !token.is_empty())
        {
            *token = Value::String("<verify-token>".to_owned());
        }
        if let Value::Object(object) = &mut normalized {
            let me = object.contains_key("user");
            let public = object.len() == 1;
            match self.editions {
                Editions::Normalize => {
                    if (me || public)
                        && let Some(edition) = object.get_mut("edition")
                    {
                        *edition = Value::String("<edition>".to_owned());
                    }
                    if me && let Some(modules) = object.get_mut("enterprise_modules") {
                        *modules = Value::Array(Vec::new());
                    }
                }
                Editions::Keep {
                    public_as_community,
                } => {
                    if public_as_community
                        && public
                        && let Some(edition) = object.get_mut("edition")
                    {
                        *edition = Value::String("community".to_owned());
                    }
                }
            }
        }
        normalized
    }

    fn value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(s) => Value::String(self.string(s)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.value(v)).collect()),
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .map(|(key, v)| {
                        let value = if key == "recipient_tag" && v.is_string() {
                            Value::String("<recipient-tag>".to_owned())
                        } else if key == "recipient" && v["tag"].is_string() {
                            let mut recipient = v.clone();
                            recipient["tag"] = Value::String("<recipient-tag>".to_owned());
                            self.value(&recipient)
                        } else if key == "access_version" && v.is_string() {
                            Value::String("<access-version>".to_owned())
                        } else {
                            self.value(v)
                        };
                        (self.text(key), value)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn string(&mut self, s: &str) -> String {
        if s.parse::<jiff::Timestamp>().is_ok() {
            "<timestamp>".to_owned()
        } else if s.starts_with("tlv_") {
            "<api-key>".to_owned()
        } else if s.starts_with("whsec_") {
            "<webhook-secret>".to_owned()
        } else if let Some((page, _)) = s.split_once("?ref=") {
            format!("{}?ref=<referral-code>", self.text(page))
        } else {
            self.text(s)
        }
    }

    /// A `Set-Cookie` value: the session cookie's value becomes `<cookie>`, unless it is empty
    /// (the cookie that clears the session).
    pub fn set_cookie(&mut self, header: &str) -> String {
        let cookie = [SESSION_COOKIE, PORTAL_COOKIE]
            .into_iter()
            .map(|name| format!("{name}="))
            .find_map(|prefix| header.strip_prefix(&prefix).map(|rest| (prefix, rest)));
        match cookie {
            Some((prefix, rest)) => {
                let end = rest.find(';').unwrap_or(rest.len());
                if end == 0 {
                    header.to_owned()
                } else {
                    format!("{prefix}<cookie>{}", &rest[end..])
                }
            }
            None => self.text(header),
        }
    }
}

/// The first UUID in `text` (8-4-4-4-12 hexadecimal digits, not inside a longer run of
/// hexadecimal digits): its byte offset and the UUID.
fn find_uuid(text: &str) -> Option<(usize, &str)> {
    const LEN: usize = 36;
    let bytes = text.as_bytes();
    if bytes.len() < LEN {
        return None;
    }
    (0..=bytes.len() - LEN).find_map(|start| {
        let candidate = &bytes[start..start + LEN];
        let shaped = candidate.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
        let before = start.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(start + LEN).copied();
        let bounded = !before.is_some_and(|b| b.is_ascii_hexdigit() || b == b'-')
            && !after.is_some_and(|b| b.is_ascii_hexdigit() || b == b'-');
        (shaped && bounded).then(|| (start, &text[start..start + LEN]))
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    const A: &str = "0b9e3f8e-6c2a-4f4e-9a59-1d2a3b4c5d6e";
    const B: &str = "7F1C2D3E-4A5B-4C6D-8E9F-A0B1C2D3E4F5";

    #[test]
    fn an_access_version_is_replaced_and_a_null_one_stays() {
        let mut normalizer = Normalizer::new();
        let body =
            serde_json::json!([{ "access_version": "0f".repeat(32) }, { "access_version": null }]);
        assert_eq!(
            normalizer.body(&body),
            serde_json::json!([{ "access_version": "<access-version>" }, { "access_version": null }])
        );
    }

    #[test]
    fn a_tag_is_replaced_only_inside_a_recipient() {
        let mut normalizer = Normalizer::new();
        let body = json!({
            "recipient": { "tag": "mac", "has_email": true },
            "recipient_tag": "mac",
            "tag": "kept",
            "items": [{ "tag": "kept" }],
        });
        assert_eq!(
            normalizer.body(&body),
            json!({
                "recipient": { "tag": "<recipient-tag>", "has_email": true },
                "recipient_tag": "<recipient-tag>",
                "tag": "kept",
                "items": [{ "tag": "kept" }],
            })
        );
    }

    #[test]
    fn ids_are_numbered_by_first_appearance_everywhere() {
        let mut n = Normalizer::new();
        assert_eq!(
            n.text(&format!("organization_id={A}")),
            "organization_id=<id-1>"
        );
        assert_eq!(
            n.text(&format!("/v1/business-units/{B}/members?u={A}")),
            "/v1/business-units/<id-2>/members?u=<id-1>"
        );
        // Case does not make a different ID.
        assert_eq!(n.text(&B.to_lowercase()), "<id-2>");
        // Not a UUID: too long a hexadecimal run, or a different shape.
        assert_eq!(n.text(&format!("{A}0")), format!("{A}0"));
        assert_eq!(n.text("0b9e3f8e-6c2a-4f4e-9a59"), "0b9e3f8e-6c2a-4f4e-9a59");
    }

    #[test]
    fn bodies_replace_ids_timestamps_api_keys_and_reported_editions() {
        let mut n = Normalizer::new();
        let me = json!({
            "user": { "id": A, "email": "ana@example.com" },
            "edition": "enterprise",
            "business_units": [{ "id": B, "created_at": "2026-12-01T10:00:00.123456Z" }],
            "key": "tlv_abc_def",
            "secret": "whsec_abc",
            "url": "https://jobs.example.com/careers/acme/jobs/1?ref=aB3dE5",
            "count": 3,
        });
        assert_eq!(
            n.body(&me),
            json!({
                // Keys are visited in order: `business_units` before `user`.
                "user": { "id": "<id-2>", "email": "ana@example.com" },
                "edition": "<edition>",
                "business_units": [{ "id": "<id-1>", "created_at": "<timestamp>" }],
                "key": "<api-key>",
                "secret": "<webhook-secret>",
                "url": "https://jobs.example.com/careers/acme/jobs/1?ref=<referral-code>",
                "count": 3,
            })
        );
        // IDs as keys too (permissions per unit).
        assert_eq!(
            n.body(&json!({ "units": { B: ["jobs.read"] } })),
            json!({ "units": { "<id-1>": ["jobs.read"] } })
        );
        assert_eq!(
            n.body(&json!({ "edition": "enterprise" })),
            json!({ "edition": "<edition>" })
        );
        // The edition of a role is part of the contract and stays.
        let role = json!({ "id": "client_reviewer", "edition": "enterprise" });
        assert_eq!(n.body(&role), role);
        // Dates and other strings stay.
        assert_eq!(n.body(&json!("2026-12-01")), json!("2026-12-01"));
    }

    #[test]
    fn only_the_session_cookie_value_is_replaced() {
        let mut n = Normalizer::new();
        assert_eq!(
            n.set_cookie("__Host-veytor_session=AbC_123; HttpOnly; Secure; SameSite=Lax; Path=/"),
            "__Host-veytor_session=<cookie>; HttpOnly; Secure; SameSite=Lax; Path=/"
        );
        let cleared = "__Host-veytor_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0";
        assert_eq!(n.set_cookie(cleared), cleared);
    }

    #[test]
    fn the_portal_cookie_value_is_replaced_too() {
        let mut n = Normalizer::new();
        assert_eq!(
            n.set_cookie("__Host-veytor_portal=XyZ-789; HttpOnly; Secure; SameSite=Lax; Path=/"),
            "__Host-veytor_portal=<cookie>; HttpOnly; Secure; SameSite=Lax; Path=/"
        );
        let cleared = "__Host-veytor_portal=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0";
        assert_eq!(n.set_cookie(cleared), cleared);
    }

    #[test]
    fn a_missing_verify_token_is_not_masked() {
        let mut n = Normalizer::new();
        for token in [json!(null), json!("")] {
            let body = json!({ "verify_token": token });
            assert_eq!(n.body(&body), body);
        }
        assert_eq!(n.body(&json!({})), json!({}));
        assert_eq!(
            n.body(&json!({ "verify_token": "abc" })),
            json!({ "verify_token": "<verify-token>" })
        );
    }

    proptest! {
        /// No UUID survives normalization, equal IDs get equal placeholders, and different IDs
        /// get different ones.
        #[test]
        fn every_id_is_replaced_consistently(
            picks in prop::collection::vec(0usize..4, 1..12),
            separators in prop::collection::vec("[ /=:,g-z]{1,3}", 12),
        ) {
            let ids: Vec<String> = (0..4).map(|_| uuid::Uuid::new_v4().to_string()).collect();
            let text: String = picks
                .iter()
                .zip(&separators)
                .map(|(pick, sep)| format!("{}{sep}", ids[*pick]))
                .collect();
            let mut n = Normalizer::new();
            let normalized = n.text(&text);
            prop_assert!(find_uuid(&normalized).is_none(), "{}", normalized);
            let placeholders: Vec<String> = normalized
                .split('<')
                .skip(1)
                .map(|part| part.split('>').next().unwrap().to_owned())
                .collect();
            prop_assert_eq!(placeholders.len(), picks.len());
            for (i, a) in picks.iter().enumerate() {
                for (j, b) in picks.iter().enumerate() {
                    prop_assert_eq!(a == b, placeholders[i] == placeholders[j]);
                }
            }
        }
    }
}
