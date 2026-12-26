//! The startup warning of the compliance export settings (consent and privacy spec §7.9). Alone
//! in its test binary: another test that reaches the same log statement with no subscriber would
//! race with the capture.

use std::io::Write;
use std::sync::{Arc, Mutex};

use ats_ee::compliance::EnterpriseExporter;
use ats_ee::gated::Licensed;

const DIR: &str = "VEYTOR_COMPLIANCE_EXPORT_DIR";
const MAX_BYTES: &str = "VEYTOR_COMPLIANCE_EXPORT_MAX_BYTES";
const TIMEOUT_SECS: &str = "VEYTOR_COMPLIANCE_EXPORT_TIMEOUT_SECS";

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

/// What the composed extensions log at startup with these variables.
fn startup_log(variables: &[(&str, &str)]) -> String {
    let exporter = EnterpriseExporter::from_lookup(|name| {
        variables
            .iter()
            .find(|(variable, _)| *variable == name)
            .map(|(_, value)| (*value).to_owned())
    });
    let mut extensions = ats_ee::extensions_with_keys(&ats_ee::license::keys::production(), "")
        .expect("the Enterprise extensions are configured");
    extensions.compliance_exporter = Arc::new(Licensed::new(exporter, extensions.license.clone()));
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || extensions.log_startup_warnings());
    let log = captured.0.lock().expect("the log buffer").clone();
    String::from_utf8(log).expect("UTF-8 logs")
}

#[test]
fn startup_names_each_missing_or_invalid_variable_and_no_value() {
    let good = [
        (DIR, "/srv/secret-spool"),
        (MAX_BYTES, "73519"),
        (TIMEOUT_SECS, "4417"),
    ];
    let cases: [(&str, Option<&str>); 8] = [
        (DIR, None),
        (DIR, Some("relative/secret-spool")),
        (MAX_BYTES, None),
        (MAX_BYTES, Some("secret-bytes")),
        (MAX_BYTES, Some("0")),
        (TIMEOUT_SECS, Some("secret-seconds")),
        (TIMEOUT_SECS, Some("0")),
        (TIMEOUT_SECS, Some("-4417")),
    ];
    for (broken, value) in cases {
        let mut variables: Vec<_> = good
            .iter()
            .copied()
            .filter(|(name, _)| *name != broken)
            .collect();
        variables.extend(value.map(|value| (broken, value)));
        let log = startup_log(&variables);
        assert_eq!(log.matches("WARN").count(), 1, "{broken} {value:?}: {log}");
        for name in [DIR, MAX_BYTES, TIMEOUT_SECS] {
            assert_eq!(
                log.contains(name),
                name == broken,
                "{broken} {value:?}: {log}"
            );
        }
        for secret in ["secret", "73519", "4417"] {
            assert!(!log.contains(secret), "{broken} {value:?}: {log}");
        }
    }

    // One warning names them all.
    let log = startup_log(&[]);
    assert_eq!(log.matches("WARN").count(), 1, "{log}");
    assert!(log.contains(&format!("{DIR}, {MAX_BYTES}")), "{log}");

    // A configured server, with the timeout set or left to its default, logs nothing.
    assert_eq!(startup_log(&good), "");
    assert_eq!(startup_log(&good[..2]), "");
}
