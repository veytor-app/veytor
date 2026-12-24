//! ADR 0016 A1: what a child behind the extraction boundary can and cannot do. Each child is
//! started by the same [`Launcher`] and isolates itself in the same `child_main` as the
//! extraction child.
#![cfg(target_os = "linux")]

use std::io::{Read as _, Write as _};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::time::Duration;

use ats_workers::extraction::{ChildError, Launcher, MAX_INPUT_BYTES, TIME_LIMIT, sandbox};

fn probe() -> Launcher {
    Launcher::new(env!("CARGO_BIN_EXE_ats-sandbox-probe"))
}

async fn ask(request: String) -> Result<String, ChildError> {
    let answer = probe().run(request.as_bytes()).await?;
    Ok(String::from_utf8(answer).expect("UTF-8"))
}

/// A call outside the allow list kills the child; it never gets an answer to give.
async fn assert_killed(request: String) {
    let outcome = ask(request.clone()).await;
    // SIGSYS, the seccomp kill: not a panic and not an answer.
    let killed = matches!(
        &outcome,
        Err(ChildError::Failed(status)) if status.signal() == Some(libc::SIGSYS)
    );
    assert!(killed, "{request}: {outcome:?}");
}

#[tokio::test]
async fn an_isolated_child_answers_over_its_pipes() {
    let long = "x".repeat(3 * 1024 * 1024);
    assert_eq!(ask(format!("echo {long}")).await.unwrap(), long);
}

#[tokio::test]
async fn the_child_cannot_reach_files_sockets_or_other_processes() {
    let directory = std::env::temp_dir().join(format!("ats-probe-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    let stored = directory.join("stored-resume.pdf");
    std::fs::write(&stored, "secret").unwrap();
    let socket = directory.join("service.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();

    for request in [
        format!("read {}", stored.display()),
        format!("read /proc/{}/environ", std::process::id()),
        format!("metadata {}", stored.display()),
        format!("write {}", directory.join("new").display()),
        format!("connect {}", socket.display()),
        format!("tcp {}", tcp.local_addr().unwrap()),
        "spawn".to_owned(),
        "thread".to_owned(),
    ] {
        assert_killed(request).await;
    }
    assert!(!directory.join("new").exists());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn the_child_inherits_no_environment_and_no_descriptor() {
    assert_eq!(ask("environment".to_owned()).await.unwrap(), "0");
    let file = std::fs::File::open(env!("CARGO_BIN_EXE_ats-sandbox-probe")).unwrap();
    rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).unwrap();
    let request = format!("descriptor {}", file.as_raw_fd());
    assert_eq!(ask(request).await.unwrap(), "denied");
}

#[tokio::test]
async fn a_child_past_a_limit_gives_nothing() {
    let allocated = ask(format!("allocate {}", 600 * 1024 * 1024)).await;
    assert!(
        matches!(allocated, Err(ChildError::Aborted)),
        "{allocated:?}"
    );
    let spun = probe()
        .time_limit(Duration::from_millis(500))
        .run(b"spin")
        .await;
    assert!(matches!(spun, Err(ChildError::TimedOut)), "{spun:?}");
    let flooded = ask("flood".to_owned()).await;
    assert!(
        matches!(flooded, Err(ChildError::OutputTooLarge)),
        "{flooded:?}"
    );
    let crashed = ask("crash".to_owned()).await;
    assert!(matches!(crashed, Err(ChildError::Failed(_))), "{crashed:?}");
    let oversized = probe().run(&vec![0; MAX_INPUT_BYTES + 1]).await;
    assert!(
        matches!(oversized, Err(ChildError::InputTooLarge)),
        "{oversized:?}"
    );
    // The launcher still works after every failure.
    assert_eq!(ask("echo again".to_owned()).await.unwrap(), "again");
}

/// A probe started without the launcher, so that nothing but its own limits can end it.
fn orphan(argument: &str, request: &str) -> std::process::Child {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ats-sandbox-probe"))
        .arg(argument)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    child
}

#[test]
fn an_isolated_child_has_a_processor_time_limit_above_the_wall_clock_limit() {
    let mut child = orphan("none", "announce-and-spin");
    let mut ready = [0; 5];
    child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
    let limits = std::fs::read_to_string(format!("/proc/{}/limits", child.id())).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();

    let cpu = limits
        .lines()
        .find(|line| line.starts_with("Max cpu time"))
        .unwrap();
    let values: Vec<&str> = cpu.split_whitespace().skip(3).take(2).collect();
    let expected = sandbox::CPU_SECONDS.to_string();
    assert_eq!(values, [expected.as_str(), expected.as_str()]);
    assert!(sandbox::CPU_SECONDS > TIME_LIMIT.as_secs());
}

#[test]
fn a_looping_child_ends_without_its_parent() {
    let status = orphan("short-cpu", "spin").wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
}

#[test]
fn the_filesystem_domain_alone_denies_every_path() {
    // Landlock restricts the calling thread only, so this test's thread is the one confined.
    std::thread::spawn(|| {
        sandbox::deny_filesystem().expect("Landlock ABI 3 or later, fully enforced");
        let denied = std::fs::read("/proc/self/status").unwrap_err();
        assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
    })
    .join()
    .unwrap();
}
