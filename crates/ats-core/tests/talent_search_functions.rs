//! The SQL functions of the talent search statement (ADR 0012 sections 1 and 3).

use ats_core::country_packs::DistanceUnit;
use ats_core::db;
use ats_core::geo::{LatLon, distance};
use ats_core::testing::TestDatabase;
use sqlx::PgPool;

async fn database() -> (TestDatabase, PgPool) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    (test_db, pool)
}

async fn matches(pool: &PgPool, config: &str, document: &str, query: &str) -> Option<bool> {
    sqlx::query_scalar(
        "SELECT to_tsvector($1::regconfig, $2) @@ talvoro_or_tsquery($1::regconfig, $3)",
    )
    .bind(config)
    .bind(document)
    .bind(query)
    .fetch_one(pool)
    .await
    .expect("match")
}

#[tokio::test]
async fn the_query_matches_any_of_its_stemmed_words() {
    let (_test_db, pool) = database().await;
    for (config, document, query, expected) in [
        ("english", "managing teams", "cobol\nmanaged", true),
        ("portuguese", "desenvolvedores", "desenvolvedor", true),
        ("simple", "managing", "managed", false),
        ("english", "a well-known engineer", "well-known", true),
        ("english", "java", "cobol\nfortran", false),
        // Query syntax and quotes are words, never operators.
        ("english", "java", "!java & (cobol) <-> 'x':*", true),
        ("simple", "o'brien", "o'brien \\", true),
    ] {
        assert_eq!(
            matches(&pool, config, document, query).await,
            Some(expected),
            "{config}: {document:?} against {query:?}"
        );
    }
}

#[tokio::test]
async fn a_text_without_words_has_no_query() {
    let (_test_db, pool) = database().await;
    for query in ["", "   ", "the of and", "!&|()"] {
        assert_eq!(
            matches(&pool, "english", "the", query).await,
            None,
            "{query:?}"
        );
    }
}

#[tokio::test]
async fn the_sql_distance_is_the_rust_distance() {
    let (_test_db, pool) = database().await;
    let points: Vec<(f64, f64)> = [-90.0, -45.5, -23.55, 0.0, 37.77, 60.0, 90.0]
        .into_iter()
        .flat_map(|latitude| {
            [-180.0, -122.42, -46.63, 0.0, 57.58, 180.0]
                .into_iter()
                .map(move |longitude| (latitude, longitude))
        })
        .collect();
    let (latitudes, longitudes): (Vec<f64>, Vec<f64>) = points.iter().copied().unzip();
    let rows: Vec<(f64, f64, f64, f64, f64)> = sqlx::query_as(
        "WITH points AS (
             SELECT * FROM unnest($1::float8[], $2::float8[]) AS p (lat, lon)
         )
         SELECT a.lat, a.lon, b.lat, b.lon, talvoro_haversine_km(a.lat, a.lon, b.lat, b.lon)
         FROM points a CROSS JOIN points b",
    )
    .bind(latitudes)
    .bind(longitudes)
    .fetch_all(&pool)
    .await
    .expect("distances");
    assert_eq!(rows.len(), points.len() * points.len());
    let point = |latitude, longitude| LatLon {
        latitude,
        longitude,
    };
    for (lat_a, lon_a, lat_b, lon_b, km) in rows {
        let expected = distance(point(lat_a, lon_a), point(lat_b, lon_b), DistanceUnit::Km);
        assert!(
            (km - expected).abs() < 1e-6,
            "({lat_a}, {lon_a}) to ({lat_b}, {lon_b}): {km} != {expected}"
        );
    }
}
