//! The WhatsApp template check (outreach spec §5.9, §7.6): on activation, on an edit of an
//! active sequence, and after an account change.

mod common;
#[path = "common/fast_apply.rs"]
mod fast_apply;

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::auth::SessionSettings;
use ats_core::messaging::ChannelKind;
use ats_core::messaging::templates::{TemplateButton, TemplateDefinition, TemplateText};
use ats_core::outreach::template_check::TemplateCheck;
use ats_core::repo::messaging_accounts::NewStoredAccount;
use ats_core::repo::outreach::template_checks::{self, Input};
use ats_core::testing::tenant_tx;
use ats_core::testing::{self, fake_channel::FakeChannel};
use axum::Router;
use common::{AuthApp, ORIGIN, TestResponse, call};
use fast_apply::{Opened, open_job, publish_job};
use serde_json::{Value, json};

const POINTER: &str = "/steps/1/whatsapp_template";

struct World {
    app: AuthApp,
    opened: Opened,
    router: Router,
    channel: FakeChannel,
}

fn definition(language: &str) -> TemplateDefinition {
    TemplateDefinition {
        status: "APPROVED".to_owned(),
        language: language.to_owned(),
        body_parameters: 1,
        text: TemplateText {
            header: Some("A role for you".to_owned()),
            body: "Hello {{1}}, we are hiring.".to_owned(),
            footer: Some("Reply STOP to end".to_owned()),
            buttons: vec![TemplateButton {
                quick_reply: true,
                text: "STOP".to_owned(),
            }],
        },
    }
}

impl World {
    async fn new(slug: &str) -> Self {
        let app = AuthApp::new().await;
        let opened = open_job(&app, slug).await;
        let channel = FakeChannel::new(ChannelKind::Whatsapp);
        channel.set_template("intro", vec![definition("en_US")]);
        let mut state = AppState::new(app.pool.clone(), testing::digest_keys())
            .with_clock(app.clock.clone())
            .with_passwords(app.passwords.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            });
        state.secrets = Some(common::test_secret_keys());
        state.screening_hash_key = Some(testing::screening_hash_key());
        state.template_reader = Some(Arc::new(channel.clone()));
        let router = ats_api::app::router(state, LayerConfig::default());
        Self {
            app,
            opened,
            router,
            channel,
        }
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> TestResponse {
        call(&self.router, method, uri, &self.opened.owner, body).await
    }

    /// Creates the organization's WhatsApp account and returns its ID.
    async fn account(&self, number: &str) -> String {
        let response = self
            .call(
                "POST",
                "/v1/messaging/accounts",
                Some(json!({
                    "kind": "whatsapp",
                    "display_name": "Recruiting",
                    "sender_id": number,
                    "provider_account_id": format!("9{number}"),
                    "access_secret": "access-token-of-the-account",
                    "webhook_secret": format!("webhook-secret-of-{number}-0123456789"),
                })),
            )
            .await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["id"].as_str().unwrap().to_owned()
    }

    fn steps(parameters: &[&str]) -> Value {
        json!([
            {"channel":"email","wait_days":0,"subject":"Hello","body":"A role for you."},
            {"channel":"whatsapp","wait_days":2,"whatsapp_template":
                {"name":"intro","language":"en_US","parameters":parameters}},
        ])
    }

    async fn sequence(&self, job: &str) -> String {
        let response = self
            .call(
                "POST",
                &format!(
                    "/v1/business-units/{}/jobs/{job}/outreach-sequences",
                    self.opened.unit
                ),
                Some(json!({"name":"S","locale":"en-US","steps":Self::steps(&["{first_name}"])})),
            )
            .await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["id"].as_str().unwrap().to_owned()
    }

    fn path(&self, sequence: &str) -> String {
        format!(
            "/v1/business-units/{}/outreach-sequences/{sequence}",
            self.opened.unit
        )
    }

    async fn activate(&self, sequence: &str) -> TestResponse {
        self.call("POST", &format!("{}/activate", self.path(sequence)), None)
            .await
    }

    async fn new_sequence(&self) -> String {
        self.sequence(&self.opened.job.to_string()).await
    }

    async fn state(&self) -> (Vec<String>, Vec<String>) {
        (
            testing::snapshot(&self.app.pool, "outreach_sequences").await,
            testing::snapshot(&self.app.pool, "outreach_template_checks").await,
        )
    }

    async fn checks(&self) -> Vec<Value> {
        testing::snapshot(&self.app.pool, "outreach_template_checks")
            .await
            .iter()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect()
    }

    async fn tasks(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name = $1")
            .bind(template_checks::QUEUE)
            .fetch_one(&self.app.pool)
            .await
            .unwrap()
    }

    fn job(&self) -> TemplateCheck {
        TemplateCheck {
            pool: self.app.pool.clone(),
            clock: self.app.clock.clone(),
            reader: Some(Arc::new(self.channel.clone())),
            secrets: Some(common::test_secret_keys()),
            lock_timeout: std::time::Duration::from_secs(5),
        }
    }

    fn input(&self, account: &str) -> Input {
        Input {
            organization_id: self.opened.organization.as_uuid(),
            account_id: account.parse().unwrap(),
        }
    }

    /// Whether the claim would find a passing check of the account as it is now.
    async fn passes(&self, account: &str) -> bool {
        let mut tx = tenant_tx(&self.app.pool, self.opened.organization).await;
        let id = ats_core::ids::ChannelAccountId::from_uuid(account.parse().unwrap());
        let current = ats_core::repo::messaging_accounts::get(&mut tx, id)
            .await
            .unwrap()
            .unwrap();
        template_checks::passing(&mut tx, id, current.updated_at, "intro", "en_US")
            .await
            .unwrap()
            .is_some()
    }
}

fn refused(response: &TestResponse, code: &str) {
    assert_eq!(response.status, 422, "{}", response.text);
    assert_eq!(
        response.json()["errors"][0]["pointer"],
        POINTER,
        "{}",
        response.text
    );
    assert_eq!(
        response.json()["errors"][0]["code"],
        code,
        "{}",
        response.text
    );
}

#[tokio::test]
async fn activation_refuses_each_failing_template_and_changes_nothing() {
    let world = World::new("template-refusals").await;
    let sequence = world.new_sequence().await;
    refused(&world.activate(&sequence).await, "no_channel_account");
    world.account("15550000001").await;
    let before = world.state().await;

    let mut pending = definition("en_US");
    pending.status = "PENDING".to_owned();
    let mut two = definition("en_US");
    two.body_parameters = 2;
    let mut no_stop = definition("en_US");
    no_stop.text.buttons.clear();
    for (definitions, code) in [
        (Vec::new(), "template.missing"),
        (vec![definition("pt_BR")], "template.language"),
        (vec![pending], "template.not_approved"),
        (vec![two], "template.parameter_count"),
        (vec![no_stop], "template.stop_button"),
    ] {
        world.channel.set_template("intro", definitions);
        refused(&world.activate(&sequence).await, code);
        assert_eq!(world.state().await, before, "{code}");
    }

    for blocked in [0, 1, 2, 3] {
        let mut found = definition("en_US");
        match blocked {
            0 => found.text.header = Some("men only".to_owned()),
            1 => found.text.body = "For men only, {{1}}.".to_owned(),
            2 => found.text.footer = Some("men only".to_owned()),
            _ => found.text.buttons.push(TemplateButton {
                quick_reply: true,
                text: "men only".to_owned(),
            }),
        }
        world.channel.set_template("intro", vec![found]);
        let response = world.activate(&sequence).await;
        assert_eq!(response.status, 422, "{blocked} {}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], POINTER);
        assert_eq!(world.state().await, before, "{blocked}");
    }

    world.channel.set_templates_unreachable(true);
    assert_eq!(world.activate(&sequence).await.status, 503);
    assert_eq!(world.state().await, before);
}

#[tokio::test]
async fn activation_and_step_edits_record_the_passing_check() {
    let world = World::new("template-passes").await;
    let account = world.account("15550000002").await;
    let sequence = world.new_sequence().await;
    assert!(world.channel.template_reads().is_empty());

    let response = world.activate(&sequence).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(world.passes(&account).await);
    let rows = world.checks().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["fixed_text"]["header"], "A role for you");
    assert_eq!(rows[0]["body_parameters"], 1);

    // A new name reads nothing; new steps are checked.
    let path = world.path(&sequence);
    let renamed = world
        .call("PATCH", &path, Some(json!({"name":"Renamed"})))
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(world.channel.template_reads().len(), 1);
    let before = world.state().await;
    let edited = world
        .call(
            "PATCH",
            &path,
            Some(json!({"steps":World::steps(&["{first_name}", "{job_title}"])})),
        )
        .await;
    refused(&edited, "template.parameter_count");
    assert_eq!(world.state().await, before);
}

#[tokio::test]
async fn a_sequence_without_a_whatsapp_step_calls_no_provider() {
    let world = World::new("template-none").await;
    let response = world
        .call(
            "POST",
            &format!(
                "/v1/business-units/{}/jobs/{}/outreach-sequences",
                world.opened.unit, world.opened.job
            ),
            Some(json!({"name":"E","locale":"en-US","steps":[
                {"channel":"email","wait_days":0,"subject":"Hello","body":"A role."}]})),
        )
        .await;
    let sequence = response.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(world.activate(&sequence).await.status, 200);
    assert!(world.channel.template_reads().is_empty());
}

#[tokio::test]
async fn an_account_change_during_the_read_writes_nothing() {
    let world = World::new("template-race").await;
    let account = world.account("15550000003").await;
    let sequence = world.new_sequence().await;
    let before = world.state().await;
    let (router, token) = (world.router.clone(), world.opened.owner.clone());
    let path = format!("/v1/messaging/accounts/{account}");
    world.channel.on_next_template_read(Box::new(move || {
        Box::pin(async move {
            let body = json!({"sender_id":"15550000004"});
            let changed = call(&router, "PATCH", &path, &token, Some(body)).await;
            assert_eq!(changed.status, 200, "{}", changed.text);
        })
    }));
    let response = world.activate(&sequence).await;
    assert_eq!(response.status, 503, "{}", response.text);
    assert_eq!(world.state().await, before);
}

#[tokio::test]
async fn a_sequence_change_during_the_read_writes_nothing() {
    let world = World::new("template-sequence-race").await;
    world.account("15550000014").await;
    let sequence = world.new_sequence().await;
    let (router, token) = (world.router.clone(), world.opened.owner.clone());
    let path = world.path(&sequence);
    world.channel.on_next_template_read(Box::new(move || {
        Box::pin(async move {
            let body = json!({"name":"Renamed meanwhile"});
            let changed = call(&router, "PATCH", &path, &token, Some(body)).await;
            assert_eq!(changed.status, 200, "{}", changed.text);
        })
    }));
    let response = world.activate(&sequence).await;
    assert_eq!(response.status, 503, "{}", response.text);
    let (sequences, checks) = world.state().await;
    let stored: Value = serde_json::from_str(&sequences[0]).unwrap();
    assert_eq!(stored["name"], "Renamed meanwhile");
    assert_eq!(stored["status"], "draft");
    assert!(checks.is_empty());
}

#[tokio::test]
async fn the_check_passes_a_template_that_one_active_step_still_matches() {
    let world = World::new("template-two-counts").await;
    let account = world.account("15550000015").await;
    let old = world.new_sequence().await;
    assert_eq!(world.activate(&old).await.status, 200);

    // The provider's template now takes two parameters, and a second sequence maps both.
    let mut two = definition("en_US");
    two.body_parameters = 2;
    two.text.body = "Hello {{1}}, we are hiring a {{2}}.".to_owned();
    world.channel.set_template("intro", vec![two]);
    let job = publish_job(&world.app, world.opened.unit, &world.opened.owner).await;
    let new = world.sequence(&job).await;
    let steps = json!({"steps":World::steps(&["{first_name}", "{job_title}"])});
    let edited = world.call("PATCH", &world.path(&new), Some(steps)).await;
    assert_eq!(edited.status, 200, "{}", edited.text);
    assert_eq!(world.activate(&new).await.status, 200);

    world.job().run(world.input(&account)).await.unwrap();
    assert!(world.passes(&account).await);
    assert_eq!(world.checks().await[0]["body_parameters"], 2);

    let archived = world
        .call("POST", &format!("{}/archive", world.path(&new)), None)
        .await;
    assert_eq!(archived.status, 200, "{}", archived.text);
    world.job().run(world.input(&account)).await.unwrap();
    assert!(!world.passes(&account).await);
}

#[tokio::test]
async fn each_account_write_enqueues_a_check_that_replaces_the_stale_result() {
    let world = World::new("template-recheck").await;
    let account = world.account("15550000005").await;
    assert_eq!(world.tasks().await, 1);
    let sequence = world.new_sequence().await;
    assert_eq!(world.activate(&sequence).await.status, 200);
    assert!(world.passes(&account).await);

    let path = format!("/v1/messaging/accounts/{account}");
    let patched = world
        .call("PATCH", &path, Some(json!({"sender_id":"15550000006"})))
        .await;
    assert_eq!(patched.status, 200, "{}", patched.text);
    assert_eq!(world.tasks().await, 2);
    assert!(!world.passes(&account).await);
    world.job().run(world.input(&account)).await.unwrap();
    assert!(world.passes(&account).await);

    // A duplicate changes nothing more.
    let written = world.state().await;
    world.app.clock.advance(std::time::Duration::from_secs(60));
    world.job().run(world.input(&account)).await.unwrap();
    assert_eq!(world.state().await, written);

    // A replacement: the old account writes nothing, the new one fails the missing template.
    let disabled = world.call("POST", &format!("{path}/disable"), None).await;
    assert_eq!(disabled.status, 200, "{}", disabled.text);
    let replacement = world.account("15550000007").await;
    assert_eq!(world.tasks().await, 3);
    assert!(!world.passes(&replacement).await);
    world.channel.set_template("intro", Vec::new());
    world.job().run(world.input(&account)).await.unwrap();
    assert_eq!(world.state().await, written);
    world.job().run(world.input(&replacement)).await.unwrap();
    let rows = world.checks().await;
    let row = rows
        .iter()
        .find(|row| row["account_id"] == replacement.as_str())
        .unwrap();
    assert_eq!(row["passed"], false);
    assert!(!world.passes(&replacement).await);
}

#[tokio::test]
async fn the_check_writes_nothing_for_an_account_that_changed_during_the_read() {
    let world = World::new("template-job-race").await;
    let account = world.account("15550000008").await;
    let sequence = world.new_sequence().await;
    assert_eq!(world.activate(&sequence).await.status, 200);
    let path = format!("/v1/messaging/accounts/{account}");
    let patched = world
        .call("PATCH", &path, Some(json!({"sender_id":"15550000009"})))
        .await;
    assert_eq!(patched.status, 200, "{}", patched.text);
    let before = world.state().await;
    let (router, token) = (world.router.clone(), world.opened.owner.clone());
    world.channel.on_next_template_read(Box::new(move || {
        Box::pin(async move {
            let body = json!({"sender_id":"15550000010"});
            call(&router, "PATCH", &path, &token, Some(body)).await;
        })
    }));
    world.job().run(world.input(&account)).await.unwrap();
    assert_eq!(world.state().await, before);
    assert_eq!(world.tasks().await, 3);
}

#[tokio::test]
async fn two_jobs_judge_the_same_template_by_their_own_guardrail() {
    let world = World::new("template-two-jobs").await;
    let account = world.account("15550000011").await;
    let second = open_job_in_portuguese(&world).await;
    let mut found = definition("en_US");
    // A phrase that only the Portuguese rules block.
    let phrases = include_str!("../../ats-core/src/country_packs/generic/job_phrases.pt-BR.tsv");
    let phrase = phrases
        .lines()
        .find_map(|row| row.strip_prefix("generic.sex.preference\t"))
        .unwrap();
    found.text.header = Some(phrase.to_owned());
    world.channel.set_template("intro", vec![found]);

    let english = world.new_sequence().await;
    let portuguese = world.sequence(&second).await;
    refused_by_guardrail(&world.activate(&portuguese).await);
    let response = world.activate(&english).await;
    assert_eq!(response.status, 200, "{}", response.text);
    // The stored result is shared by every job: the guardrail is not part of it.
    world.job().run(world.input(&account)).await.unwrap();
    assert!(world.passes(&account).await);
}

#[tokio::test]
async fn a_rolled_back_account_write_enqueues_nothing_and_checks_are_tenant_scoped() {
    let world = World::new("template-isolation").await;
    let mut tx = tenant_tx(&world.app.pool, world.opened.organization).await;
    let new = NewStoredAccount {
        id: ats_core::ids::ChannelAccountId::new(),
        kind: ChannelKind::Whatsapp,
        display_name: "Rolled back".to_owned(),
        sender_id: "15550000012".to_owned(),
        provider_account_id: "915550000012".to_owned(),
        access_secret: vec![1; 64],
        webhook_secret: Some(vec![2; 64]),
        webhook_secret_digest: Some([3; 32]),
        verify_token: Some(vec![4; 64]),
        templates: Default::default(),
    };
    ats_core::repo::messaging_accounts::insert(
        &mut tx,
        &new,
        ats_core::ai::Clock::now(world.app.clock.as_ref()),
    )
    .await
    .unwrap();
    drop(tx);
    assert_eq!(world.tasks().await, 0);

    let account = world.account("15550000013").await;
    let sequence = world.new_sequence().await;
    assert_eq!(world.activate(&sequence).await.status, 200);
    let other = open_job(&world.app, "template-foreign").await;
    let mut tx = tenant_tx(&world.app.pool, other.organization).await;
    let id = ats_core::ids::ChannelAccountId::from_uuid(account.parse().unwrap());
    let checks = world.checks().await;
    let revision = checks[0]["account_revision"].as_str().unwrap();
    let seen = template_checks::passing(&mut tx, id, revision.parse().unwrap(), "intro", "en_US")
        .await
        .unwrap();
    assert_eq!(seen, None);
    assert!(
        template_checks::references(&mut tx)
            .await
            .unwrap()
            .is_empty()
    );
    drop(tx);
    let foreign = Input {
        organization_id: other.organization.as_uuid(),
        account_id: account.parse().unwrap(),
    };
    let before = world.state().await;
    world.job().run(foreign).await.unwrap();
    assert_eq!(world.state().await, before);
}

fn refused_by_guardrail(response: &TestResponse) {
    assert_eq!(response.status, 422, "{}", response.text);
    assert_eq!(response.json()["errors"][0]["pointer"], POINTER);
}

/// Another open job of the same unit, in `pt-BR`.
async fn open_job_in_portuguese(world: &World) -> String {
    let job = publish_job(&world.app, world.opened.unit, &world.opened.owner).await;
    let update = format!("UPDATE jobs SET language = 'pt-BR' WHERE id = '{job}'");
    testing::system_execute(&world.app.pool, &update).await;
    job
}
