//! Large pools from a committed seed: set-based copies of one stored profile, with vectors of
//! 768 dimensions drawn around Gaussian clusters.

use ats_core::ai::ProviderKind;
use ats_core::ids::BusinessUnitId;
use ats_core::talent::EmbeddingConfiguration;
use uuid::Uuid;

use super::{Profile, World};

pub const DIMENSIONS: usize = 768;
const CLUSTERS: usize = 100;
/// The spread of a vector around its cluster's centre, per component.
const SPREAD: f64 = 0.7;
const BATCH: usize = 1_000;
const PROFILES: &str = "FROM talent_profiles t CROSS JOIN copies c,
    LATERAL jsonb_populate_record(t, jsonb_build_object('id', c.profile,
        'candidate_id', c.candidate, 'resume_parse_id', c.parse,
        'ai_scoring_grant_id', c.scoring, 'talent_pool_grant_id', c.pool_grant,
        'experience_months', CASE WHEN ($2 + c.n) % 5 = 0 THEN 60 ELSE 12 END)) r
    WHERE t.candidate_id = $1";

/// The configuration the seeded embeddings were made under.
pub fn configuration() -> EmbeddingConfiguration {
    EmbeddingConfiguration {
        provider: ProviderKind::OpenAiCompatible,
        model: "seeded".to_owned(),
        endpoint: None,
        account_generation: None,
    }
}

/// SplitMix64, so the pool is the same on every run and no crate is needed.
pub struct Generator {
    state: u64,
    centres: Vec<Vec<f64>>,
}

impl Generator {
    pub fn new(seed: u64) -> Self {
        let mut generator = Self {
            state: seed,
            centres: Vec::new(),
        };
        generator.centres = (0..CLUSTERS)
            .map(|_| (0..DIMENSIONS).map(|_| generator.gaussian()).collect())
            .collect();
        generator
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// In (0, 1].
    fn uniform(&mut self) -> f64 {
        ((self.next() >> 11) + 1) as f64 / (1_u64 << 53) as f64
    }

    /// Box-Muller.
    fn gaussian(&mut self) -> f64 {
        let radius = (-2.0 * self.uniform().ln()).sqrt();
        radius * (std::f64::consts::TAU * self.uniform()).cos()
    }

    /// One vector near one of the centres.
    pub fn vector(&mut self) -> Vec<f32> {
        let centre = (self.next() % CLUSTERS as u64) as usize;
        (0..DIMENSIONS)
            .map(|d| (self.centres[centre][d] + SPREAD * self.gaussian()) as f32)
            .collect()
    }
}

/// The words every seeded profile is found by.
pub const WORDS: &str = "engineer";

impl World {
    /// Stores `count` consented profiles with embeddings in `unit`, which belongs to this
    /// world's organization. Every fifth one has five years of experience, the others one.
    pub async fn seeded_pool(&self, unit: BusinessUnitId, generator: &mut Generator, count: usize) {
        assert_eq!(unit, self.unit);
        let template = self
            .profile(Profile {
                words: WORDS,
                months: 12,
                ..Profile::default()
            })
            .await
            .as_uuid();
        let digest = configuration().digest(DIMENSIONS);
        // The template stays without an embedding.
        let mut done = 0;
        while done < count {
            let size = BATCH.min(count - done);
            let vectors: Vec<String> = (0..size)
                .map(|_| serde_json::to_string(&generator.vector()).expect("a vector"))
                .collect();
            self.copy(template, &vectors, done, &digest).await;
            done += size;
        }
    }

    async fn copy(&self, template: Uuid, vectors: &[String], first: usize, digest: &str) {
        let mut tx = self.raw().await;
        sqlx::query(
            "CREATE TEMP TABLE copies ON COMMIT DROP AS
             SELECT n, v AS embedding, gen_random_uuid() AS candidate,
                    gen_random_uuid() AS scoring, gen_random_uuid() AS pool_grant,
                    gen_random_uuid() AS document, gen_random_uuid() AS parse,
                    gen_random_uuid() AS profile
             FROM unnest($1::text[]) WITH ORDINALITY AS u(v, n)",
        )
        .bind(vectors)
        .execute(&mut *tx)
        .await
        .expect("the new ids");
        for (table, from) in [
            (
                "candidates",
                "FROM candidates t CROSS JOIN copies c,
                 LATERAL jsonb_populate_record(t, jsonb_build_object('id', c.candidate,
                     'email', c.candidate || '@acme.test')) r
             WHERE t.id = $1",
            ),
            (
                "privacy_consents",
                "FROM privacy_consents t CROSS JOIN copies c,
                 LATERAL jsonb_populate_record(t, jsonb_build_object('candidate_id', c.candidate,
                     'id', CASE t.purpose WHEN 'ai_scoring' THEN c.scoring
                         ELSE c.pool_grant END)) r
             WHERE t.candidate_id = $1",
            ),
            (
                "candidate_documents",
                "FROM candidate_documents t CROSS JOIN copies c,
                 LATERAL jsonb_populate_record(t, jsonb_build_object('id', c.document,
                     'candidate_id', c.candidate, 'object_key', 'key/' || c.document)) r
             WHERE t.candidate_id = $1",
            ),
            (
                "resume_parses",
                "FROM resume_parses t CROSS JOIN copies c,
                 LATERAL jsonb_populate_record(t, jsonb_build_object('id', c.parse,
                     'candidate_id', c.candidate, 'document_id', c.document,
                     'consent_grant_id', c.scoring)) r
             WHERE t.candidate_id = $1",
            ),
            ("talent_profiles", PROFILES),
        ] {
            // A generated column takes no value.
            let columns: String = sqlx::query_scalar(
                "SELECT string_agg(quote_ident(attname), ', ' ORDER BY attnum)
                 FROM pg_attribute
                 WHERE attrelid = $1::regclass AND attnum > 0 AND NOT attisdropped
                   AND attgenerated = ''",
            )
            .bind(table)
            .fetch_one(&mut *tx)
            .await
            .expect("the columns");
            let selected = format!("r.{}", columns.replace(", ", ", r."));
            let statement = format!("INSERT INTO {table} ({columns}) SELECT {selected} {from}");
            let mut copy = sqlx::query(&statement).bind(template);
            if table == "talent_profiles" {
                copy = copy.bind(i64::try_from(first).expect("a count"));
            }
            copy.execute(&mut *tx).await.expect("a copy");
        }
        // In the generator's order, so the graph is built the same way each run.
        sqlx::query(
            "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id,
                 candidate_id, talent_profile_id, text_digest, model, dimensions,
                 config_digest, embedding, ai_scoring_grant_id, talent_pool_grant_id)
             SELECT $1, $2, candidate, profile, sha256('x'), 'seeded', $3, $4,
                    embedding::vector, scoring, pool_grant
             FROM copies ORDER BY n",
        )
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(i32::try_from(DIMENSIONS).expect("a dimension"))
        .bind(digest)
        .execute(&mut *tx)
        .await
        .expect("the embeddings");
        tx.commit().await.expect("commit");
    }
}
