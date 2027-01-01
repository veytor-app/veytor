//! ATS-009 §5. The migration applies the same limit to existing and new organizations.

use std::borrow::Cow;

use ats_core::db::{self, MIGRATOR};
use ats_core::repo::organizations;
use ats_core::testing::{self, TestDatabase};
use sqlx::migrate::Migrator;

#[tokio::test]
async fn outreach_daily_cap_defaults_to_forty_across_the_upgrade() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    let previous = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|migration| migration.version < 20270102002075)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&pool).await.unwrap();
    let (existing, _) = testing::create_organization(&pool, "existing").await;
    MIGRATOR.run(&pool).await.unwrap();
    let (new, _) = testing::create_organization(&pool, "new").await;
    for id in [existing, new] {
        let mut tx = testing::tenant_tx(&pool, id).await;
        let organization = organizations::current(&mut tx).await.unwrap().unwrap();
        assert_eq!(organization.outreach_daily_cap, 40);
        tx.commit().await.unwrap();
    }
}
