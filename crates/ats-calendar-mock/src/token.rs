//! The ID tokens and key set, signed with a committed key that protects nothing.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::{Value, json};

const KEY_PEM: &str = include_str!("../keys/test-only.key.pem");
const MODULUS_HEX: &str = include_str!("../keys/test-only.modulus.hex");

pub(crate) struct Signer(RsaKeyPair);

impl Signer {
    pub fn new() -> Self {
        let der: String = KEY_PEM
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        let der = STANDARD.decode(der).expect("the committed key is base64");
        Self(RsaKeyPair::from_pkcs8(&der).expect("the committed key is PKCS #8 RSA"))
    }

    pub fn key_set(&self, kid: &str) -> Value {
        let modulus = hex::decode(MODULUS_HEX.trim()).expect("the committed modulus is hex");
        json!({ "keys": [{
            "kty": "RSA", "use": "sig", "alg": "RS256", "kid": kid,
            "n": URL_SAFE_NO_PAD.encode(modulus), "e": "AQAB",
        }] })
    }

    pub fn sign(&self, kid: &str, claims: &Value) -> String {
        let segment = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let signed = format!(
            "{}.{}",
            segment(&json!({ "alg": "RS256", "typ": "JWT", "kid": kid })),
            segment(claims)
        );
        let mut signature = vec![0; self.0.public().modulus_len()];
        self.0
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signed.as_bytes(),
                &mut signature,
            )
            .expect("signing with the committed key");
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}
