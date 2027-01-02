mod phone;

fn main() -> std::process::ExitCode {
    let community = ats_core::extensions::Extensions::community;
    // The server starts itself again, with arguments, to read a resume (ADR 0016 A1). That child
    // must run before anything starts a thread.
    if std::env::args_os().len() > 1 {
        return ats_api::cli::main(community());
    }
    run(community())
}

#[tokio::main]
async fn run(extensions: ats_core::extensions::Extensions) -> std::process::ExitCode {
    if phone::serve(extensions, |api, _, _| Ok(api)).await.is_ok() {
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
