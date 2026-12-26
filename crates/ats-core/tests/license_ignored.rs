//! The Community build's `license.ignored` log (enterprise license spec §6.6). Alone in its test
//! binary: it runs itself again with the license variable set or unset, so no process changes its
//! own environment.

use std::process::Command;

use ats_core::extensions::license::{CommunityLicenseGate, LicenseGate};

const CHILD: &str = "LICENSE_IGNORED_CHILD";
const VALUE: &str = "vtylic1.never-logged";

/// What the gate logs at startup in a process of its own, with `key` as the license variable.
fn startup_logs(key: Option<&str>) -> String {
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .args([
            "the_community_gate_says_that_a_license_key_is_ignored",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env_remove("VEYTOR_LICENSE_KEY");
    if let Some(key) = key {
        command.env("VEYTOR_LICENSE_KEY", key);
    }
    let output = command.output().expect("the child runs");
    let text = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert!(output.status.success(), "{text}");
    text
}

#[test]
fn the_community_gate_says_that_a_license_key_is_ignored() {
    if std::env::var_os(CHILD).is_some() {
        tracing_subscriber::fmt().with_ansi(false).init();
        CommunityLicenseGate.log_startup_events();
        return;
    }
    let logs = startup_logs(Some(VALUE));
    assert_eq!(logs.matches("license.ignored").count(), 1, "{logs}");
    assert!(!logs.contains("never-logged"), "{logs}");
    let logs = startup_logs(None);
    assert!(!logs.contains("license.ignored"), "{logs}");
}
