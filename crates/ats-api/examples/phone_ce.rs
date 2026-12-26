mod phone;

fn main() -> std::process::ExitCode {
    let community = ats_core::extensions::Extensions::community;
    // The API reads a resume in a child of its own binary, which here is this example. The child
    // must isolate itself before any thread starts, so it runs before the runtime.
    if std::env::args().nth(1).as_deref() == Some(ats_workers::resume_jobs::EXTRACT_COMMAND) {
        return ats_api::cli::main(community());
    }
    let served = tokio::runtime::Runtime::new()
        .is_ok_and(|runtime| runtime.block_on(phone::serve(community())).is_ok());
    if served {
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("Community phone test server failed");
    std::process::ExitCode::FAILURE
}

#[test]
fn publishes_only_accepted_challenges_once_and_privately() {
    use ats_core::{
        country_packs::NoticeLocale,
        identity::{CodeMessage, RecordedCode},
        ids::OrganizationId,
    };
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut delivery = RecordedCode {
        organization: OrganizationId::new(),
        destination: "+12025550123".into(),
        locale: NoticeLocale::EnUs,
        challenge_id: uuid::Uuid::new_v4(),
        message: CodeMessage::Notice {
            link: "notice".into(),
        },
    };
    phone::publish(dir.path(), &delivery).unwrap();
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    for link in [None, Some("https://example.test/recover#handle")] {
        delivery.challenge_id = uuid::Uuid::new_v4();
        let code = "001234".to_string();
        delivery.message = match link {
            None => CodeMessage::Code {
                code,
                organization_name: "Test".into(),
            },
            Some(url) => CodeMessage::Recovery {
                code,
                link: url.into(),
            },
        };
        phone::publish(dir.path(), &delivery).unwrap();
        let file = dir.path().join(format!("{}.json", delivery.challenge_id));
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert!(
            value
                == serde_json::json!({"organization_id":delivery.organization,"challenge_id":delivery.challenge_id,"destination":delivery.destination,"code":"001234","kind":if link.is_some() {"recovery"} else {"code"},"link":link})
        );
        assert!(phone::publish(dir.path(), &delivery).is_err());
    }
}
