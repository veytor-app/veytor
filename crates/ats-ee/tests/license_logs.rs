//! The license logs (enterprise license spec §6.6). Alone in its test binary: another test that
//! reaches the same log statement with no subscriber would race with the capture.

use std::io::Write;
use std::sync::{Arc, Mutex};

use ats_core::extensions::license::LicenseGate;
use ats_core::ids::OrganizationId;
use ats_ee::license::PublicKey;
use ats_ee::license::gate::EnterpriseLicenseGate;
use ats_ee::license::issue::{keygen, public_key_from_text, sign};
use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

const PRIVATE: &[u8] = include_bytes!("fixtures/test-license-private-key.pk8");
const PUBLIC: &str = include_str!("fixtures/test-license-key.pub");
const BASE: i64 = 1_798_761_600;
const DAY: i64 = 86_400;

fn instant(second: i64) -> Timestamp {
    Timestamp::from_second(second).expect("a timestamp in range")
}

fn organization(n: u128) -> OrganizationId {
    OrganizationId::from_uuid(Uuid::from_u128(n))
}

fn payload(license: u128, org: u128) -> Value {
    json!({
        "license_id": Uuid::from_u128(license),
        "licensee": "Acme GmbH",
        "org_id": organization(org).as_uuid(),
        "tier": "enterprise",
        "max_seats": 25,
        "enabled_modules": ["sso_saml"],
        "issued_at": instant(BASE).to_string(),
        "expires_at": instant(BASE + DAY).to_string(),
    })
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("the log buffer").extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Spec §6.6: one event per key, `license.expired` once, one `license.ignored` for the entries
/// beyond the 64th, and nothing of a key or of a rejected payload in any line.
#[test]
fn startup_and_expiry_logs_carry_no_key_material() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let trusted = [PublicKey::test(
        public_key_from_text(PUBLIC).expect("the test public key"),
    )];
    let foreign_signer = keygen().expect("a key pair").0;
    let valid = sign(payload(5, 1).to_string().as_bytes(), PRIVATE).expect("signs");
    let mut secret = payload(6, 2);
    secret["licensee"] = json!("Rejected Licensee Ltd");
    let foreign = sign(secret.to_string().as_bytes(), &foreign_signer).expect("signs");
    secret["max_seats"] = json!(0);
    let invalid = sign(secret.to_string().as_bytes(), PRIVATE).expect("signs");
    let keys = [valid.as_str(), &foreign, &invalid, "not-a-key"].join(",");

    tracing::subscriber::with_default(subscriber, || {
        let gate = EnterpriseLicenseGate::new(&keys, &trusted);
        gate.log_startup_events();
        gate.status(organization(1), instant(BASE));
        gate.status(organization(1), instant(BASE + 2 * DAY));
        gate.status(organization(1), instant(BASE + 3 * DAY));
        tracing::debug!(?gate);
        // Sixty-four entries are read; the two after them are only counted.
        let mut entries = vec![""; 1];
        entries.extend(["unread-entry"; 66]);
        EnterpriseLicenseGate::new(&entries.join(","), &[]).log_startup_events();
    });

    let logs =
        String::from_utf8(captured.0.lock().expect("the log buffer").clone()).expect("UTF-8 logs");
    let count = |needle: &str| logs.matches(needle).count();
    assert_eq!(count("license.loaded"), 1, "{logs}");
    assert_eq!(count("license.rejected"), 3 + 64, "{logs}");
    assert_eq!(count("license.ignored"), 1, "{logs}");
    assert!(logs.contains("ignored=2"), "{logs}");
    assert_eq!(count("license.expired"), 1, "{logs}");
    assert_eq!(count("license.test_keys_trusted"), 1, "{logs}");
    let expired = logs
        .lines()
        .find(|line| line.contains("license.expired"))
        .expect("the expiry line");
    let org_id = format!(" org_id={}", organization(1));
    assert!(expired.contains(&org_id), "{expired}");
    assert!(!expired.contains("organization_id"), "{expired}");
    for reason in ["bad_signature", "invalid_payload", "malformed"] {
        assert!(logs.contains(reason), "{logs}");
    }
    for key in [&valid, &foreign, &invalid] {
        for segment in key.split('.').skip(1) {
            assert!(!logs.contains(&segment[..32]), "{logs}");
        }
    }
    assert!(!logs.contains("not-a-key"), "{logs}");
    assert!(!logs.contains("unread-entry"), "{logs}");
    assert!(!logs.contains("Rejected Licensee"), "{logs}");
}
