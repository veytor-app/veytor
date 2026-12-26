//! Nothing of a mailed-in message reaches the logs (resume matching spec §7.12). Its own binary:
//! the capture is this thread's subscriber.

mod common;
#[path = "common/inbound_email.rs"]
mod mail;
#[path = "common/fast_apply.rs"]
mod support;

use common::CapturedLogs;
use mail::{fixture_with_limit, message, ok, pass, verified};

#[tokio::test]
async fn logs_hold_no_address_subject_or_file_name() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let f = fixture_with_limit(1).await;
    let relay = f.key("relay", true).await;
    let from = "ana@domain-canary.test";
    let received = ok(&f
        .deliver(&relay, Some(&f.job), verified(from, "id-canary@x"))
        .await);
    ok(&f.review(&received, "accept").await);
    // A collision, a refused sender and the hourly limit.
    let other = message(
        &pass("domain-canary.test"),
        from,
        "id-canary@x",
        "other file",
    );
    assert_eq!(f.deliver(&relay, Some(&f.job), other).await.status, 409);
    let unverified = message("", from, "2@x", "resume");
    assert_eq!(f.deliver(&relay, None, unverified).await.status, 422);
    let second = verified("bia@domain-canary.test", "3@x");
    assert_eq!(f.deliver(&relay, None, second).await.status, 429);

    let logs = logs.contents();
    assert!(logs.contains("inbound-email"), "not logged: {logs}");
    for canary in [
        "domain-canary",
        "SUBJECT-canary",
        "id-canary",
        "cv.pdf",
        "Ana Souza",
    ] {
        assert!(!logs.contains(canary), "{canary} is in the logs");
    }
}
