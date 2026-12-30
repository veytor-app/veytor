//! Migration importer spec §10, the differential test: a file that is imported and committed
//! leaves the same candidates and applications as the same rows typed into the REST API by a
//! person, on two organizations built alike.
//!
//! **The declared projection:** each candidate's name, keys, country and locale, and each
//! application's job and stage. IDs, timestamps and activity dates are not compared. Rows the
//! planner refuses for validation, destination or retention reasons are left out of the REST run.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::auth::OrgRole;
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId, PipelineStageId, UserId};
use ats_core::imports::Target;
use ats_core::imports::commit::{self, CommitJob, CommitSettings, Confirmation, Requested};
use ats_core::imports::model::{Mapping, MappingDefaults, ValueMappings};
use ats_core::jobs::{self, JobStatus};
use ats_core::repo::imports::{self as store, RowFilter};
use ats_core::testing;
use ats_core::testing::resumes::RecordingResumeQueue;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Map, Value, json};

use common::imports::{Preview, previewed};
use common::{AuthApp, TestResponse, call, session_for};

const FIELDS: [(Target, &str); 9] = [
    (Target::FullName, "full_name"),
    (Target::Email, "email"),
    (Target::Phone, "phone"),
    (Target::LinkedinUrl, "linkedin_url"),
    (Target::TaxId, "tax_id"),
    (Target::CountryCode, "country_code"),
    (Target::Locale, "locale"),
    (Target::Job, "job"),
    (Target::Stage, "stage"),
];

/// The keys of a person, as picks from small pools, so that rows collide with each other and
/// with the candidates already there. Each pick is `(value, spelling)`.
#[derive(Debug, Clone, Copy)]
struct Keys {
    email: Option<(usize, usize)>,
    phone: Option<(usize, usize)>,
    linkedin: Option<(usize, usize)>,
    tax_id: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
struct Person {
    name: usize,
    keys: Keys,
    country: Option<(usize, usize)>,
    locale: Option<(usize, usize)>,
    /// The job, and the stage of it, when one is named.
    job: Option<(usize, Option<usize>)>,
}

/// Which value of a row is not usable, so that the planner refuses it.
#[derive(Debug, Clone, Copy)]
enum Broken {
    Name,
    Email,
    Phone,
    Job,
}

const NAMES: [&str; 3] = ["Ana Lima", "Bo Reyes", "Caio Souza"];
const EMAILS: [[&str; 3]; 4] = [
    ["p0@example.test", "P0@Example.TEST", "  p0@example.test "],
    ["p1@example.test", "P1@EXAMPLE.TEST", "p1@example.test "],
    ["p2@example.test", "p2@Example.test", " p2@example.test"],
    ["p3@example.test", "P3@example.test", "p3@example.test"],
];
const PHONES: [[&str; 3]; 3] = [
    ["+14155550101", "+1 415 555 0101", "+1 (415) 555-0101"],
    ["+14155550102", "+1 415 555 0102", "+1-415-555-0102"],
    ["+5511987654321", "+55 11 98765-4321", "+55 (11) 98765-4321"],
];
const LINKEDIN: [[&str; 3]; 3] = [
    [
        "https://www.linkedin.com/in/ana-lima",
        "https://linkedin.com/in/Ana-Lima/",
        "http://br.linkedin.com/in/ana-lima",
    ],
    [
        "https://www.linkedin.com/in/bo-reyes",
        "https://www.linkedin.com/in/Bo-Reyes",
        "https://www.linkedin.com/in/bo-reyes/",
    ],
    [
        "https://www.linkedin.com/in/caio-souza",
        "http://www.linkedin.com/in/caio-souza",
        "https://linkedin.com/in/Caio-Souza",
    ],
];
const TAX_IDS: [[&str; 3]; 3] = [
    ["529.982.247-25", "52998224725", " 529.982.247-25 "],
    ["111.444.777-35", "11144477735", "111.444.777-35"],
    ["123.456.789-09", "12345678909", "123.456.789-09"],
];
/// `(what a file may say, what a person picks)`.
const LOCALES: [[&str; 3]; 2] = [["en-US", "en_us", "EN-US"], ["pt-BR", "pt_BR", "PT-br"]];
/// `(what a person picks, what a file may also say)`.
const COUNTRIES: [[&str; 3]; 2] = [["BR", "br", "BRA"], ["US", "us", "USA"]];

fn pick<const N: usize>(values: usize) -> impl Strategy<Value = Option<(usize, usize)>> {
    prop::option::of((0..values, 0..N))
}

fn person() -> impl Strategy<Value = Person> {
    let keys = (pick::<3>(4), pick::<3>(3), pick::<3>(3), pick::<3>(3)).prop_map(
        |(email, phone, linkedin, tax_id)| Keys {
            email,
            phone,
            linkedin,
            tax_id,
        },
    );
    (
        0..NAMES.len(),
        keys,
        pick::<3>(2),
        pick::<3>(2),
        prop::option::of((0..2usize, prop::option::of(0..3usize))),
    )
        .prop_map(|(name, mut keys, country, locale, job)| {
            // Everyone has a key.
            if keys.email.is_none()
                && keys.phone.is_none()
                && keys.linkedin.is_none()
                && keys.tax_id.is_none()
            {
                keys.email = Some((name, 0));
            }
            Person {
                name,
                keys,
                country,
                locale,
                job,
            }
        })
}

fn row() -> impl Strategy<Value = (Person, Option<Broken>)> {
    let broken = prop_oneof![
        1 => Just(Broken::Name),
        1 => Just(Broken::Email),
        1 => Just(Broken::Phone),
        1 => Just(Broken::Job),
    ];
    (person(), prop::option::weighted(0.1, broken))
}

impl Person {
    /// The file's cells, by target name. `spelled` keeps the file's spelling.
    fn cells(&self, broken: Option<Broken>) -> BTreeMap<&'static str, String> {
        let mut cells = BTreeMap::new();
        cells.insert("full_name", NAMES[self.name].to_owned());
        let mut put = |name, value: Option<&str>| {
            if let Some(value) = value {
                cells.insert(name, value.to_owned());
            }
        };
        put("email", self.keys.email.map(|(v, s)| EMAILS[v][s]));
        put("phone", self.keys.phone.map(|(v, s)| PHONES[v][s]));
        put(
            "linkedin_url",
            self.keys.linkedin.map(|(v, s)| LINKEDIN[v][s]),
        );
        put("tax_id", self.keys.tax_id.map(|(v, s)| TAX_IDS[v][s]));
        put("country_code", self.country.map(|(v, s)| COUNTRIES[v][s]));
        put("locale", self.locale.map(|(v, s)| LOCALES[v][s]));
        if let Some((job, stage)) = self.job {
            put("job", Some(["j0", "j1"][job]));
            put("stage", stage.map(|stage| ["s0", "s1", "s2"][stage]));
        }
        match broken {
            Some(Broken::Name) => cells.insert("full_name", String::new()),
            Some(Broken::Email) => cells.insert("email", "not-an-email".to_owned()),
            Some(Broken::Phone) => cells.insert("phone", "no phone".to_owned()),
            Some(Broken::Job) => cells.insert("job", "ghost".to_owned()),
            None => None,
        };
        cells
    }

    /// The `POST …/candidates` body a person types for this row.
    fn body(&self) -> Map<String, Value> {
        let mut body = Map::new();
        body.insert("full_name".into(), json!(NAMES[self.name]));
        if let Some((v, s)) = self.keys.email {
            body.insert("email".into(), json!(EMAILS[v][s]));
        }
        if let Some((v, s)) = self.keys.phone {
            body.insert("phone".into(), json!(PHONES[v][s]));
        }
        if let Some((v, s)) = self.keys.linkedin {
            body.insert("linkedin_url".into(), json!(LINKEDIN[v][s]));
        }
        if let Some((v, s)) = self.keys.tax_id {
            body.insert(
                "tax_id".into(),
                json!({ "kind": "cpf", "value": TAX_IDS[v][s] }),
            );
        }
        if let Some((v, _)) = self.country {
            body.insert("country_code".into(), json!(COUNTRIES[v][0]));
        }
        if let Some((v, _)) = self.locale {
            body.insert("locale".into(), json!(LOCALES[v][0]));
        }
        body
    }
}

struct Side {
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    session: String,
    unit_country: &'static str,
    jobs: [String; 2],
    /// Per job, its active stages in board order.
    stages: [Vec<String>; 2],
}

impl Side {
    async fn send(&self, app: &AuthApp, method: &str, suffix: &str, body: Value) -> TestResponse {
        let uri = format!("/v1/business-units/{}{suffix}", self.unit);
        let body = (!body.is_null()).then_some(body);
        call(&app.router, method, &uri, &self.session, body).await
    }

    async fn ok(&self, app: &AuthApp, method: &str, suffix: &str, body: Value) -> Value {
        let response = self.send(app, method, suffix, body).await;
        assert!(response.status.is_success(), "{suffix} {}", response.text);
        response.json()
    }

    /// A unit in `unit_country` with two open jobs and the candidates of `existing`.
    async fn seed(
        app: &AuthApp,
        slug: &str,
        unit_country: &'static str,
        existing: &[Person],
    ) -> Self {
        let (org, unit) = testing::create_organization(&app.pool, slug).await;
        let update = format!(
            "UPDATE business_units SET country_code = '{unit_country}' WHERE id = '{unit}'"
        );
        testing::system_execute(&app.pool, &update).await;
        let email = format!("owner@{slug}.example");
        let owner = testing::insert_user(&app.pool, org, &email, OrgRole::Owner, None).await;
        let session = session_for(&app.pool, org, owner).await;
        let mut side = Self {
            org,
            unit,
            owner,
            session,
            unit_country,
            jobs: Default::default(),
            stages: Default::default(),
        };
        for job in 0..2 {
            let title = json!({ "title": format!("Job {job}") });
            let created = side.ok(app, "POST", "/jobs", title).await;
            let id = created["id"].as_str().unwrap().to_owned();
            jobs::testing::set_job_status(
                &app.pool,
                JobId::from_uuid(id.parse().unwrap()),
                JobStatus::Open,
                app.clock.now(),
            )
            .await;
            let uri = format!("/jobs/{id}/stages");
            let listed = side.ok(app, "GET", &uri, Value::Null).await;
            side.stages[job] = listed["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|stage| stage["category"] == "active")
                .map(|stage| stage["id"].as_str().unwrap().to_owned())
                .collect();
            assert!(side.stages[job].len() >= 3, "{listed}");
            side.jobs[job] = id;
        }
        for person in existing {
            let response = side.create(app, person.body()).await;
            // A person that shares a key with an earlier one is not there twice.
            if response.status != 201 {
                assert_eq!(response.status, 409, "{}", response.text);
                continue;
            }
            if let Some(job) = person.job {
                let id = response.json()["id"].as_str().unwrap().to_owned();
                side.apply(app, &id, job).await;
            }
        }
        side
    }

    /// The country whose tax IDs the API accepts for a candidate of `country`.
    fn tax_country<'a>(&self, country: &'a Value) -> &'a str {
        country.as_str().unwrap_or(self.unit_country)
    }

    /// `POST …/candidates`. A Brazilian tax ID of someone whom the API would read elsewhere is
    /// entered with Brazil set, and the country is then put back (spec §10).
    async fn create(&self, app: &AuthApp, mut body: Map<String, Value>) -> TestResponse {
        let country = body.get("country_code").cloned().unwrap_or(Value::Null);
        let elsewhere = body.contains_key("tax_id") && self.tax_country(&country) != "BR";
        if elsewhere {
            body.insert("country_code".into(), json!("BR"));
        }
        let response = self
            .send(app, "POST", "/candidates", Value::Object(body))
            .await;
        if elsewhere && response.status == 201 {
            let uri = format!("/candidates/{}", response.json()["id"].as_str().unwrap());
            self.ok(app, "PATCH", &uri, json!({ "country_code": country }))
                .await;
        }
        response
    }

    /// The application and the move a person makes; an application that exists stays.
    async fn apply(&self, app: &AuthApp, candidate: &str, (job, stage): (usize, Option<usize>)) {
        let uri = format!("/jobs/{}/applications", self.jobs[job]);
        let response = self
            .send(app, "POST", &uri, json!({ "candidate_id": candidate }))
            .await;
        if response.status == 409 {
            return;
        }
        assert_eq!(response.status, 201, "{}", response.text);
        let application = response.json();
        let Some(stage) = stage else { return };
        let to = &self.stages[job][stage];
        if application["stage_id"] == json!(to) {
            return;
        }
        let uri = format!(
            "/applications/{}/move-stage",
            application["id"].as_str().unwrap()
        );
        let body = json!({
            "from_stage_id": application["stage_id"],
            "to_stage_id": to,
            "expected_revision": application["revision"],
        });
        self.ok(app, "POST", &uri, body).await;
    }

    /// Run B: the row as a person would type it (spec §10).
    async fn type_row(&self, app: &AuthApp, person: &Person) {
        let body = person.body();
        let response = self.create(app, body.clone()).await;
        let candidate = if response.status == 201 {
            response.json()["id"].as_str().unwrap().to_owned()
        } else {
            assert_eq!(response.status, 409, "{body:?} {}", response.text);
            let conflicts = response.json()["conflicts"].as_array().unwrap().clone();
            let holder = conflicts[0]["candidate_id"].clone();
            if conflicts.iter().any(|c| c["candidate_id"] != holder)
                || conflicts.iter().all(|c| c["key"] == "phone")
            {
                return;
            }
            let holder = holder.as_str().unwrap().to_owned();
            let uri = format!("/candidates/{holder}");
            let stored = self.ok(app, "GET", &uri, Value::Null).await;
            let mut lacking: Map<String, Value> = ["email", "phone", "tax_id", "linkedin_url"]
                .into_iter()
                .filter(|key| stored[*key].is_null())
                .filter_map(|key| Some((key.to_owned(), body.get(key)?.clone())))
                .collect();
            let elsewhere =
                lacking.contains_key("tax_id") && self.tax_country(&stored["country_code"]) != "BR";
            if elsewhere {
                lacking.insert("country_code".into(), json!("BR"));
            }
            if !lacking.is_empty() {
                self.ok(app, "PATCH", &uri, Value::Object(lacking)).await;
            }
            if elsewhere {
                let back = json!({ "country_code": stored["country_code"] });
                self.ok(app, "PATCH", &uri, back).await;
            }
            holder
        };
        if let Some(job) = person.job {
            self.apply(app, &candidate, job).await;
        }
    }

    /// Run A: the file through the planner as the dry run stores it, then the commit. Returns
    /// which rows the REST run types.
    async fn import(
        &self,
        app: &AuthApp,
        default_country: Option<&str>,
        rows: &[(Person, Option<Broken>)],
    ) -> Vec<bool> {
        let now = app.clock.now();
        let fields = FIELDS
            .iter()
            .enumerate()
            .map(|(column, (target, _))| (*target, u32::try_from(column).unwrap()))
            .collect();
        let job = |n: usize| JobId::from_uuid(self.jobs[n].parse().unwrap());
        let stages = |n: usize| {
            (0..3)
                .map(|s| {
                    let stage = PipelineStageId::from_uuid(self.stages[n][s].parse().unwrap());
                    (format!("s{s}"), stage)
                })
                .collect()
        };
        let mapping = Mapping {
            fields,
            defaults: MappingDefaults {
                country_code: default_country.map(str::to_owned),
                locale: Some("en-US".to_owned()),
                ..MappingDefaults::default()
            },
            values: ValueMappings {
                job: (0..2).map(|n| (format!("j{n}"), Some(job(n)))).collect(),
                stage: (0..2).map(|n| (job(n), stages(n))).collect(),
            },
            ..Mapping::default()
        };
        let cells: Vec<Vec<String>> = rows
            .iter()
            .map(|(person, broken)| {
                let mut values = person.cells(*broken);
                FIELDS
                    .iter()
                    .map(|(_, name)| values.remove(name).unwrap_or_default())
                    .collect()
            })
            .collect();
        let preview = Preview {
            org: self.org,
            unit: self.unit,
            by: self.owner,
            at: now,
            mapping: &mapping,
            file: 1,
        };
        let (id, planned) = previewed(&app.pool, preview, &cells).await;
        let typed = planned
            .iter()
            .map(|row| {
                row.errors.iter().all(|error| {
                    matches!(
                        error.code.as_str(),
                        "candidate.key_held" | "candidate.phone_match_unconfirmed"
                    )
                })
            })
            .collect();
        let confirmation = Confirmation {
            batch: id,
            expected_preview_revision: 1,
            confirmation_version: Some(commit::CONFIRMATION_VERSION),
            by: self.owner,
            trace_id: None,
            at: now,
        };
        let mut tx = testing::tenant_tx(&app.pool, self.org).await;
        let requested = commit::request(&mut tx, self.unit, confirmation)
            .await
            .unwrap();
        if requested == Requested::NothingToCommit {
            return typed;
        }
        assert_eq!(requested, Requested::Started);
        tx.commit().await.unwrap();
        let settings = CommitSettings {
            screening_hash_key: None,
            keys: testing::digest_keys(),
            clock: app.clock.clone() as Arc<dyn Clock>,
            lock_timeout: Duration::from_secs(20),
            public_origin: None,
            email: None,
            deliver_notice: None,
            phone: None,
            resumes: Arc::new(RecordingResumeQueue::default()),
        };
        let job = CommitJob {
            organization_id: self.org.as_uuid(),
            batch_id: id.as_uuid(),
            revision: 1,
        };
        commit::run(&app.pool, &settings, job).await.unwrap();
        // Every row the preview planned to write was written as planned.
        let mut tx = testing::tenant_tx(&app.pool, self.org).await;
        let stored = store::rows(&mut tx, self.unit, id, RowFilter::default(), 0, 1_000)
            .await
            .unwrap();
        for row in stored {
            assert!(row.committed_action.is_some(), "line {}", row.line);
            assert!(
                row.committed_errors
                    .iter()
                    .all(|error| error.code.as_str() != "row.preview_changed"),
                "line {}",
                row.line
            );
        }
        typed
    }

    /// The candidate graphs and the application graphs, without IDs and dates.
    async fn graph(&self, app: &AuthApp) -> Vec<String> {
        let digests = testing::digest_keys();
        let tax_ids: Vec<(String, usize)> = TAX_IDS
            .iter()
            .enumerate()
            .map(|(value, spellings)| {
                let digest = digests.tax_id_digest(self.org, "cpf", spellings[1]);
                (hex(digest.as_bytes()), value)
            })
            .collect();
        let sql = format!(
            "SELECT coalesce(json_agg(json_build_object(
                'name', c.full_name, 'email', c.email, 'phone', c.phone,
                'linkedin', c.linkedin_url, 'tax', encode(c.tax_id_digest, 'hex'),
                'country', c.country_code, 'locale', c.locale,
                'applications', (SELECT coalesce(json_agg(json_build_array(
                        a.job_id, a.current_stage_id)), '[]')
                    FROM applications a WHERE a.candidate_id = c.id))), '[]')::text
             FROM candidates c WHERE c.organization_id = '{}'",
            self.org.as_uuid()
        );
        let text: String = testing::system_scalar(&app.pool, &sql).await.unwrap();
        let candidates: Vec<Value> = serde_json::from_str(&text).unwrap();
        let mut graph: Vec<String> = candidates
            .into_iter()
            .map(|mut candidate| {
                if let Some(digest) = candidate["tax"].as_str() {
                    let value = tax_ids.iter().find(|(d, _)| d == digest);
                    candidate["tax"] = json!(value.expect("a known tax ID").1);
                }
                let mut applications: Vec<String> = candidate["applications"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|pair| {
                        let job = self
                            .jobs
                            .iter()
                            .position(|id| pair[0] == json!(id))
                            .unwrap();
                        let stage = self.stages[job]
                            .iter()
                            .position(|id| pair[1] == json!(id))
                            .unwrap();
                        format!("job {job} stage {stage}")
                    })
                    .collect();
                applications.sort();
                candidate["applications"] = json!(applications);
                candidate.to_string()
            })
            .collect();
        graph.sort();
        graph
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Both sides of one case: the file imported on one, its rows typed on the other.
async fn compare(
    app: &AuthApp,
    case: &str,
    unit_country: &'static str,
    default_country: Option<&str>,
    existing: &[Person],
    rows: &[(Person, Option<Broken>)],
) -> (Vec<String>, Vec<String>) {
    let a = Side::seed(app, &format!("import-{case}"), unit_country, existing).await;
    let b = Side::seed(app, &format!("typed-{case}"), unit_country, existing).await;
    let typed = a.import(app, default_country, rows).await;
    for ((person, _), typed) in rows.iter().zip(typed) {
        if typed {
            b.type_row(app, person).await;
        }
    }
    (a.graph(app).await, b.graph(app).await)
}

#[test]
fn an_import_and_the_rest_api_leave_the_same_candidates_and_applications() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let app = runtime.block_on(AuthApp::new());
    let mut runner = TestRunner::new(Config::with_cases(48));
    let case = std::cell::Cell::new(0);
    let unit = prop::sample::select(vec!["US", "BR"]);
    let default = prop::option::of(prop::sample::select(vec!["US", "BR"]));
    let existing = prop::collection::vec(person(), 0..4);
    let rows = prop::collection::vec(row(), 1..9);
    runner
        .run(
            &(unit, default, existing, rows),
            |(unit, default, existing, rows)| {
                case.set(case.get() + 1);
                let n = case.get().to_string();
                let (imported, typed) =
                    runtime.block_on(compare(&app, &n, unit, default, &existing, &rows));
                prop_assert_eq!(imported, typed);
                Ok(())
            },
        )
        .unwrap();
}

/// A person with a CPF, known by one email.
fn with_cpf(country: Option<(usize, usize)>) -> Person {
    Person {
        name: 0,
        keys: Keys {
            email: Some((0, 0)),
            phone: None,
            linkedin: None,
            tax_id: Some((0, 0)),
        },
        country,
        locale: None,
        job: None,
    }
}

fn assert_cpf_without_a_country(graph: &[String]) {
    assert_eq!(graph.len(), 1, "{graph:?}");
    let candidate: Value = serde_json::from_str(&graph[0]).unwrap();
    assert_eq!(candidate["tax"], 0, "{candidate}");
    assert_eq!(candidate["country"], Value::Null, "{candidate}");
}

#[tokio::test]
async fn a_brazilian_row_adds_its_cpf_to_a_candidate_without_a_country() {
    let app = AuthApp::new().await;
    let mut known = with_cpf(None);
    known.keys.tax_id = None;
    let row = (with_cpf(Some((0, 0))), None);
    let (imported, typed) = compare(&app, "join", "US", None, &[known], &[row]).await;
    assert_eq!(imported, typed);
    assert_cpf_without_a_country(&imported);
}

#[tokio::test]
async fn a_row_without_a_country_creates_a_candidate_with_the_default_countrys_cpf() {
    let app = AuthApp::new().await;
    let row = (with_cpf(None), None);
    let (imported, typed) = compare(&app, "create", "US", Some("BR"), &[], &[row]).await;
    assert_eq!(imported, typed);
    assert_cpf_without_a_country(&imported);
}
