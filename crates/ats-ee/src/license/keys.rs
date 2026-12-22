//! The keys a license may be signed with (spec §6.1). No configuration changes them: each
//! binary's `main` chooses its list.

/// The vendor's production public keys. Empty until the Board supplies the first one (spec
/// §11.1), so every key is rejected with `bad_signature`. A list, so that a new signing key can
/// be added before the old one is retired.
const PRODUCTION: &[[u8; 32]] = &[];

/// An Ed25519 public key trusted to sign licenses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicKey {
    bytes: [u8; 32],
    test: bool,
}

impl PublicKey {
    pub const fn vendor(bytes: [u8; 32]) -> Self {
        Self { bytes, test: false }
    }

    /// A test key: its licenses report `test_license`, and a server that trusts it warns that
    /// it is not for production.
    pub const fn test(bytes: [u8; 32]) -> Self {
        Self { bytes, test: true }
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    pub fn is_test(&self) -> bool {
        self.test
    }
}

/// The keys the shipped binary trusts.
pub fn production() -> Vec<PublicKey> {
    PRODUCTION.iter().copied().map(PublicKey::vendor).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_production_list_excludes_the_test_key() {
        let test_key = crate::license::issue::public_key_from_text(include_str!(
            "../../tests/fixtures/test-license-key.pub"
        ))
        .expect("the committed test public key");
        assert!(!PRODUCTION.contains(&test_key));
        assert!(production().iter().all(|key| !key.is_test()));
    }
}
