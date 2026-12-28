//! The upload step of a public application (career-site-and-fast-apply §§5.11, 7.6; ADR 0014
//! A5): admission, the orphan row that owns the object until intake commits, the bounded write,
//! and the sweep of the rows that were never taken over.
//!
//! Permits are per process. They bound capacity and fairness only: no authorization, isolation,
//! or data rule depends on them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Row};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::ai::Clock;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::repo::{micros, record_query, tenant_sql};
use crate::storage::{
    BackendFailure, ContentKind, ObjectKey, ObjectStore, StorageError, StoredObject,
};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How long after its creation the sweep may take an orphan row.
pub const ORPHAN_GRACE: SignedDuration = SignedDuration::from_hours(1);

/// How long after a write starts its object is taken to be unable to appear. S3 documents no
/// completion bound; 24 hours is the margin we accept (ADR 0014 A5).
pub const WRITE_BOUND: SignedDuration = SignedDuration::from_hours(24);

/// How long after its orphan row a write may still start.
pub const LATEST_START: SignedDuration = SignedDuration::from_mins(5);

const INSERT_ORPHAN: &str = "INSERT INTO upload_orphans
    (id, organization_id, business_unit_id, object_key, created_at, writes_end_by)
VALUES ($2, $1, $3, $4, to_timestamp($5::float8 / 1000000),
    to_timestamp($6::float8 / 1000000))";

const HOLD_ORPHAN: &str = "SELECT id FROM upload_orphans
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE";

const NEXT_DUE: &str = "SELECT id, object_key FROM upload_orphans
WHERE created_at <= to_timestamp($1::float8 / 1000000)
  AND writes_end_by <= to_timestamp($2::float8 / 1000000)
  AND id <> ALL($3)
ORDER BY created_at, id
LIMIT 1
FOR UPDATE SKIP LOCKED";

const RETIRE: &str = "DELETE FROM upload_orphans WHERE id = $1";

/// How long a request that waits for its upload permit waits.
pub const UPLOAD_WAIT: Duration = Duration::from_secs(5);

/// The public applications that can wait for a permit on one replica. Each holds its file in
/// memory.
pub const WAITING_PLACES: usize = 8;

/// The waiting places of public applications one organization can take.
pub const WAITING_PLACES_PER_ORGANIZATION: usize = 4;

/// The staff resume uploads and inbound email that can wait for a permit on one replica. Their
/// places are their own, so public applications never take them.
pub const STAFF_WAITING_PLACES: usize = 4;

/// The waiting places of staff resume uploads and inbound email one organization can take.
pub const STAFF_WAITING_PLACES_PER_ORGANIZATION: usize = 2;

/// The limits of one kind of admitted work, on one replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Permits shared by all organizations.
    pub total: usize,
    /// Permits one organization can hold at once.
    pub per_organization: usize,
}

/// The admission configuration of a replica (ADR 0014 A5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmissionSettings {
    pub upload: Limits,
    pub erasure: Limits,
    /// Pool connections neither limit may use.
    pub reserve: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionConfigError {
    #[error("every admission limit and cap must be positive")]
    NotPositive,
    #[error("the connection reserve must be at least one")]
    NoReserve,
    #[error("each admission limit must be at least twice its organization cap plus one")]
    CapTooHigh,
    #[error("the database pool is smaller than the upload and erasure limits plus the reserve")]
    PoolTooSmall,
}

impl AdmissionSettings {
    /// The startup check: refuses a configuration that could starve other requests.
    pub fn validate(&self, pool_size: usize) -> Result<(), AdmissionConfigError> {
        let limits = [self.upload, self.erasure];
        if limits
            .iter()
            .any(|l| l.total == 0 || l.per_organization == 0)
        {
            return Err(AdmissionConfigError::NotPositive);
        }
        if self.reserve == 0 {
            return Err(AdmissionConfigError::NoReserve);
        }
        if limits
            .iter()
            .any(|l| l.total < l.per_organization.saturating_mul(2).saturating_add(1))
        {
            return Err(AdmissionConfigError::CapTooHigh);
        }
        let needed = self
            .upload
            .total
            .saturating_add(self.erasure.total)
            .saturating_add(self.reserve);
        if pool_size < needed {
            return Err(AdmissionConfigError::PoolTooSmall);
        }
        Ok(())
    }
}

/// Permits under a shared limit and a cap per organization.
#[derive(Debug)]
pub struct Admission {
    total: Arc<Semaphore>,
    places: Semaphore,
    staff_places: Semaphore,
    per_organization: usize,
    organizations: Mutex<HashMap<OrganizationId, Arc<Organization>>>,
}

#[derive(Debug)]
struct Organization {
    cap: Arc<Semaphore>,
    places: Semaphore,
    staff_places: Semaphore,
}

/// Held for as long as the admitted work runs; dropping it releases both places.
#[derive(Debug)]
pub struct Permit {
    _organization: OwnedSemaphorePermit,
    _total: OwnedSemaphorePermit,
}

impl Admission {
    pub fn new(limits: Limits) -> Self {
        Self {
            total: Arc::new(Semaphore::new(limits.total)),
            places: Semaphore::new(WAITING_PLACES),
            staff_places: Semaphore::new(STAFF_WAITING_PLACES),
            per_organization: limits.per_organization,
            organizations: Mutex::new(HashMap::new()),
        }
    }

    /// A permit at once, or `None` when the organization's cap or the shared limit is full.
    pub fn try_acquire(&self, organization: OrganizationId) -> Option<Permit> {
        let own = Arc::clone(&self.organization(organization).cap)
            .try_acquire_owned()
            .ok()?;
        let total = Arc::clone(&self.total).try_acquire_owned().ok()?;
        Some(Permit {
            _organization: own,
            _total: total,
        })
    }

    /// The permit of a public application: at once, or after at most `wait` in a waiting
    /// place. `None` when no waiting place is free or the wait ends. Dropping the future gives
    /// the place back.
    ///
    /// A request first waits for its organization's cap and only then for the shared limit.
    /// So an organization at its cap is never in the way of another, and each organization
    /// has at most its cap in the line for the shared limit.
    pub async fn acquire(&self, organization: OrganizationId, wait: Duration) -> Option<Permit> {
        if let Some(permit) = self.try_acquire(organization) {
            return Some(permit);
        }
        let organization = self.organization(organization);
        let _own_place = organization.places.try_acquire().ok()?;
        let _place = self.places.try_acquire().ok()?;
        self.wait_in_line(&organization, wait).await
    }

    /// As [`Self::acquire`], for a staff resume upload or an inbound email, which wait in places
    /// of their own. The line for the permit is the same one.
    pub async fn acquire_staff(
        &self,
        organization: OrganizationId,
        wait: Duration,
    ) -> Option<Permit> {
        if let Some(permit) = self.try_acquire(organization) {
            return Some(permit);
        }
        let organization = self.organization(organization);
        let _own_place = organization.staff_places.try_acquire().ok()?;
        let _place = self.staff_places.try_acquire().ok()?;
        self.wait_in_line(&organization, wait).await
    }

    /// The permit, first come, first served: the organization's cap, then the shared limit.
    async fn wait_in_line(&self, organization: &Organization, wait: Duration) -> Option<Permit> {
        tokio::time::timeout(wait, async {
            let own = Arc::clone(&organization.cap).acquire_owned().await.ok()?;
            let total = Arc::clone(&self.total).acquire_owned().await.ok()?;
            Some(Permit {
                _organization: own,
                _total: total,
            })
        })
        .await
        .ok()
        .flatten()
    }

    /// How many public applications wait for a permit.
    pub fn waiting(&self) -> usize {
        WAITING_PLACES - self.places.available_permits()
    }

    /// How many staff resume uploads and inbound email wait for a permit.
    pub fn waiting_staff(&self) -> usize {
        STAFF_WAITING_PLACES - self.staff_places.available_permits()
    }

    fn organization(&self, id: OrganizationId) -> Arc<Organization> {
        Arc::clone(
            self.organizations
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id)
                .or_insert_with(|| {
                    Arc::new(Organization {
                        cap: Arc::new(Semaphore::new(self.per_organization)),
                        places: Semaphore::new(WAITING_PLACES_PER_ORGANIZATION),
                        staff_places: Semaphore::new(STAFF_WAITING_PLACES_PER_ORGANIZATION),
                    })
                }),
        )
    }
}

/// A file to store for a submission of `business_unit_id`.
pub struct Upload<'a> {
    pub organization: OrganizationId,
    pub business_unit_id: BusinessUnitId,
    pub bytes: &'a [u8],
    pub kind: ContentKind,
}

/// The stored object and the orphan row that owns it until intake takes it over.
#[derive(Debug)]
pub struct Staged {
    pub orphan_id: Uuid,
    pub object_key: ObjectKey,
    pub object: StoredObject,
}

#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<sqlx::Error> for UploadError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Commits the orphan row, then writes the object while holding that row. On any failure the
/// row stays, and the sweep reconciles it. A write that would start more than [`LATEST_START`]
/// after the row's time is not started: the store is reported as unreachable, so the caller can
/// retry.
pub async fn stage(
    pool: &PgPool,
    store: &dyn ObjectStore,
    upload: &Upload<'_>,
    clock: &dyn Clock,
) -> Result<Staged, UploadError> {
    stage_in(pool, store, "resumes", upload, clock).await
}

/// [`stage`] under another namespace of the organization's objects.
pub(crate) async fn stage_in(
    pool: &PgPool,
    store: &dyn ObjectStore,
    namespace: &str,
    upload: &Upload<'_>,
    clock: &dyn Clock,
) -> Result<Staged, UploadError> {
    let organization = upload.organization;
    let scope = TenantScope::new(organization);
    let orphan_id = Uuid::new_v4();
    let object_key = ObjectKey::for_organization(
        organization.as_uuid(),
        namespace,
        &Uuid::new_v4().hyphenated().to_string(),
    )
    .map_err(|_| DbError::Query("an upload object key is invalid".into()))?;

    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let created_at = clock.now();
    let writes_end_by = created_at
        .checked_add(WRITE_BOUND)
        .unwrap_or(Timestamp::MAX);
    record_query(INSERT_ORPHAN);
    sqlx::query(INSERT_ORPHAN)
        .bind(organization.as_uuid())
        .bind(orphan_id)
        .bind(upload.business_unit_id.as_uuid())
        .bind(object_key.as_str())
        .bind(micros(created_at))
        .bind(micros(writes_end_by))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;

    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    record_query(HOLD_ORPHAN);
    sqlx::query(&tenant_sql(HOLD_ORPHAN))
        .bind(organization.as_uuid())
        .bind(orphan_id)
        .fetch_one(tx.conn())
        .await?;
    if clock.now().duration_since(created_at) > LATEST_START {
        return Err(StorageError::Backend(BackendFailure::Unreachable).into());
    }
    let object = store.put(&object_key, upload.bytes, upload.kind).await?;
    tx.commit().await?;
    Ok(Staged {
        orphan_id,
        object_key,
        object,
    })
}

/// Deletes the objects of orphan rows past their grace hour and their write bound, then the
/// rows. A row whose object cannot be deleted stays for the next sweep. Returns how many rows
/// it retired.
pub async fn sweep_orphans(
    pool: &PgPool,
    store: &dyn ObjectStore,
    now: Timestamp,
) -> Result<u64, DbError> {
    let oldest = now.checked_sub(ORPHAN_GRACE).unwrap_or(Timestamp::MIN);
    let mut failed: Vec<Uuid> = Vec::new();
    let mut retired = 0;
    loop {
        let mut tx = SystemTx::begin_read_committed(pool).await?;
        let Some(row) = sqlx::query(NEXT_DUE)
            .bind(micros(oldest))
            .bind(micros(now))
            .bind(&failed)
            .fetch_optional(tx.conn())
            .await?
        else {
            tx.rollback().await?;
            return Ok(retired);
        };
        let id: Uuid = row.try_get("id")?;
        let key = ObjectKey::parse(&row.try_get::<String, _>("object_key")?)
            .map_err(|_| DbError::Query("upload_orphans holds an invalid object key".into()))?;
        if store.delete_permanently(&key).await.is_err() {
            tx.rollback().await?;
            failed.push(id);
            continue;
        }
        sqlx::query(RETIRE).bind(id).execute(tx.conn()).await?;
        tx.commit().await?;
        retired += 1;
    }
}
