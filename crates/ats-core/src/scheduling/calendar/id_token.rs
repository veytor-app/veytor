//! ID token verification (spec §7.3, ADR 0023 A1): `RS256` only, with `ring`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde_json::{Map, Value};
use subtle::ConstantTimeEq as _;

/// The clock leeway on `exp` and `iat`.
const LEEWAY_SECONDS: i64 = 60;

/// Which `iss` a provider's tokens carry.
#[derive(Debug, Clone)]
pub(crate) enum IssuerRule {
    OneOf(&'static [&'static str]),
    /// `<base>/<tid>/v2.0` of the token's own `tid`, which must not be `refused`.
    Tenant {
        base: String,
        refused: &'static str,
    },
}

impl IssuerRule {
    fn accepts(&self, claims: &Claims) -> bool {
        let Some(issuer) = claims.text("iss") else {
            return false;
        };
        match self {
            Self::OneOf(issuers) => issuers.contains(&issuer),
            Self::Tenant { base, refused } => claims.text("tid").is_some_and(|tid| {
                !tid.eq_ignore_ascii_case(refused)
                    && !tid.contains('/')
                    && issuer == format!("{base}/{tid}/v2.0")
            }),
        }
    }
}

/// One RSA public key of a provider's key set.
#[derive(Debug, Clone)]
pub(crate) struct PublicKey {
    pub kid: String,
    n: Vec<u8>,
    e: Vec<u8>,
}

/// The usable keys of a JSON Web Key Set; keys of other kinds are left out.
pub(crate) fn parse_key_set(body: &[u8]) -> Option<Vec<PublicKey>> {
    let set: Value = serde_json::from_slice(body).ok()?;
    let keys = set.get("keys")?.as_array()?;
    Some(
        keys.iter()
            .filter_map(|key| {
                let text = |name| key.get(name).and_then(Value::as_str);
                if text("kty") != Some("RSA") || text("use").is_some_and(|u| u != "sig") {
                    return None;
                }
                Some(PublicKey {
                    kid: text("kid")?.to_owned(),
                    n: URL_SAFE_NO_PAD.decode(text("n")?).ok()?,
                    e: URL_SAFE_NO_PAD.decode(text("e")?).ok()?,
                })
            })
            .collect(),
    )
}

/// The claims of a token whose signature and standard claims hold.
pub(crate) struct Claims(Map<String, Value>);

impl Claims {
    /// A claim that is a non-empty string.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    }
}

/// A token split into its parts, before anything is trusted.
pub(crate) struct Unverified<'a> {
    signed: &'a str,
    signature: Vec<u8>,
    claims: Claims,
    pub kid: String,
}

fn json_segment(segment: &str) -> Option<Map<String, Value>> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(segment).ok()?).ok()
}

/// Parses `token` and refuses every algorithm but `RS256`.
pub(crate) fn parse(token: &str) -> Option<Unverified<'_>> {
    let (signed, signature) = token.rsplit_once('.')?;
    let (header, payload) = signed.split_once('.')?;
    let header = json_segment(header)?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") || header.contains_key("crit") {
        return None;
    }
    Some(Unverified {
        signed,
        signature: URL_SAFE_NO_PAD.decode(signature).ok()?,
        claims: Claims(json_segment(payload)?),
        kid: header.get("kid")?.as_str()?.to_owned(),
    })
}

/// What the token must say.
pub(crate) struct Expected<'a> {
    pub issuer: &'a IssuerRule,
    pub client_id: &'a str,
    pub nonce: &'a str,
    pub now: Timestamp,
}

impl Unverified<'_> {
    pub fn verify(self, key: &PublicKey, expected: &Expected<'_>) -> Option<Claims> {
        RsaPublicKeyComponents {
            n: &key.n,
            e: &key.e,
        }
        .verify(
            &RSA_PKCS1_2048_8192_SHA256,
            self.signed.as_bytes(),
            &self.signature,
        )
        .ok()?;
        check(&self.claims, expected).then_some(self.claims)
    }
}

fn check(claims: &Claims, expected: &Expected<'_>) -> bool {
    let time = |name| claims.0.get(name).and_then(Value::as_i64);
    let now = expected.now.as_second();
    let audience = match claims.0.get("aud") {
        Some(Value::String(audience)) => audience == expected.client_id,
        Some(Value::Array(audiences)) => {
            audiences
                .iter()
                .any(|a| a.as_str() == Some(expected.client_id))
                && (audiences.len() == 1 || claims.text("azp") == Some(expected.client_id))
        }
        _ => false,
    };
    audience
        && expected.issuer.accepts(claims)
        && time("exp").is_some_and(|exp| now < exp.saturating_add(LEEWAY_SECONDS))
        && time("iat").is_some_and(|iat| iat <= now + LEEWAY_SECONDS)
        && claims
            .text("nonce")
            .is_some_and(|nonce| bool::from(nonce.as_bytes().ct_eq(expected.nonce.as_bytes())))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn accepted(claims: Value) -> bool {
        let Value::Object(claims) = claims else {
            return false;
        };
        let issuer = IssuerRule::Tenant {
            base: "https://login.example".to_owned(),
            refused: "personal",
        };
        check(
            &Claims(claims),
            &Expected {
                issuer: &issuer,
                client_id: "client",
                nonce: "nonce",
                now: Timestamp::from_second(NOW).expect("timestamp"),
            },
        )
    }

    fn claims() -> Value {
        json!({
            "iss": "https://login.example/t1/v2.0", "tid": "t1", "aud": "client",
            "nonce": "nonce", "exp": NOW + 600, "iat": NOW,
        })
    }

    fn with(name: &str, value: Value) -> Value {
        let mut claims = claims();
        claims[name] = value;
        claims
    }

    #[test]
    fn each_standard_claim_is_required_and_checked() {
        assert!(accepted(claims()));
        for name in ["iss", "tid", "aud", "nonce", "exp", "iat"] {
            assert!(!accepted(with(name, Value::Null)), "{name}");
        }
        assert!(!accepted(with(
            "iss",
            json!("https://login.example/t2/v2.0")
        )));
        assert!(!accepted(with("aud", json!("other"))));
        assert!(!accepted(with("nonce", json!("other"))));
        let mut personal = with("tid", json!("personal"));
        personal["iss"] = json!("https://login.example/personal/v2.0");
        assert!(!accepted(personal));
    }

    #[test]
    fn several_audiences_need_the_authorized_party() {
        assert!(accepted(with("aud", json!(["client"]))));
        let mut several = with("aud", json!(["client", "other"]));
        assert!(!accepted(several.clone()));
        several["azp"] = json!("client");
        assert!(accepted(several));
    }

    proptest! {
        #[test]
        fn the_times_hold_with_sixty_seconds_of_leeway(offset in -600_i64..600) {
            prop_assert_eq!(accepted(with("exp", json!(NOW + offset))), offset > -60);
            prop_assert_eq!(accepted(with("iat", json!(NOW + offset))), offset <= 60);
        }

        #[test]
        fn parsing_arbitrary_text_refuses_it_without_panicking(token in "\\PC{0,200}") {
            prop_assert!(parse(&token).is_none());
        }
    }

    #[test]
    fn only_rs256_is_parsed() {
        let token = |alg: &str| {
            let segment = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
            format!(
                "{}.{}.c2ln",
                segment(json!({ "alg": alg, "kid": "k" })),
                segment(claims())
            )
        };
        assert!(parse(&token("RS256")).is_some());
        for alg in ["none", "HS256", "RS512", "ES256"] {
            assert!(parse(&token(alg)).is_none(), "{alg}");
        }
    }
}
