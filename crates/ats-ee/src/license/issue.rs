//! Making and reading keys, for `veytor-license` (spec §5.3). The server calls none of this.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

use super::{LicenseError, PREFIX, PublicKey, parse_payload, segments, verify};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IssueError {
    #[error("the payload breaks a rule of the license format")]
    Payload,
    #[error("the private key is not an Ed25519 PKCS#8 document")]
    PrivateKey,
    #[error("the key would be longer than 8 KiB")]
    TooLong,
    #[error("a key pair could not be generated")]
    Generation,
}

/// A new key pair: the private key as PKCS#8 and the public key as base64url text.
pub fn keygen() -> Result<(Vec<u8>, String), IssueError> {
    let document =
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| IssueError::Generation)?;
    let pair =
        Ed25519KeyPair::from_pkcs8(document.as_ref()).map_err(|_| IssueError::Generation)?;
    Ok((
        document.as_ref().to_vec(),
        URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
    ))
}

/// The bytes of a public key as `keygen` writes it. A line starting with `#` is a comment.
pub fn public_key_from_text(text: &str) -> Option<[u8; 32]> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))?;
    URL_SAFE_NO_PAD.decode(line).ok()?.try_into().ok()
}

/// Signs `payload` after checking it against the payload rules.
pub fn issue(payload: &[u8], private_key: &[u8]) -> Result<String, IssueError> {
    parse_payload(payload, false).map_err(|_| IssueError::Payload)?;
    sign(payload, private_key)
}

/// Signs any bytes as a payload, without the rules of [`issue`]: for tests of signed payloads
/// that are not licenses.
pub fn sign(payload: &[u8], private_key: &[u8]) -> Result<String, IssueError> {
    let pair =
        Ed25519KeyPair::from_pkcs8(private_key).map_err(|_| IssueError::PrivateKey)?;
    let signed = format!("{PREFIX}.{}", URL_SAFE_NO_PAD.encode(payload));
    let signature = URL_SAFE_NO_PAD.encode(pair.sign(signed.as_bytes()).as_ref());
    let key = format!("{signed}.{signature}");
    if key.len() > super::MAX_KEY_BYTES {
        return Err(IssueError::TooLong);
    }
    Ok(key)
}

/// Who signed an inspected key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signer {
    Trusted,
    Test,
    Untrusted,
}

impl Signer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Test => "test",
            Self::Untrusted => "untrusted",
        }
    }
}

/// The payload bytes of a well-formed key, whoever signed it, and who did.
pub fn inspect(key: &str, trusted: &[PublicKey]) -> Result<(Vec<u8>, Signer), LicenseError> {
    let payload = segments(key)?.payload;
    let signer = trusted
        .iter()
        .find(|trusted| {
            !matches!(
                verify(key, std::slice::from_ref(trusted)),
                Err(LicenseError(
                    ats_core::extensions::license::RejectReason::BadSignature
                ))
            )
        })
        .map_or(Signer::Untrusted, |key| {
            if key.is_test() {
                Signer::Test
            } else {
                Signer::Trusted
            }
        });
    Ok((payload, signer))
}
