//! Each slot reserves 16 MiB. Release the bytes even if the body is never polled.
use axum::body::{Body, Bytes};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct Downloads {
    overall: Arc<Semaphore>,
    organizations: Arc<Mutex<HashMap<Uuid, Weak<Semaphore>>>>,
}

impl Default for Downloads {
    fn default() -> Self {
        Self {
            overall: Arc::new(Semaphore::new(8)),
            organizations: Default::default(),
        }
    }
}

pub(super) struct Permit {
    _process: OwnedSemaphorePermit,
    _organization: OwnedSemaphorePermit,
}

impl Downloads {
    pub(super) fn reserve(&self, organization: Uuid) -> Option<Permit> {
        let process = self.overall.clone().try_acquire_owned().ok()?;
        let mut limits = self.organizations.lock().expect("audio limits poisoned");
        limits.retain(|_, limit| limit.strong_count() > 0);
        let limit = limits
            .get(&organization)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let limit = Arc::new(Semaphore::new(2));
                limits.insert(organization, Arc::downgrade(&limit));
                limit
            });
        Some(Permit {
            _process: process,
            _organization: limit.try_acquire_owned().ok()?,
        })
    }
}

struct Response {
    active: Arc<Mutex<Option<(Bytes, Permit)>>>,
    deadline: Instant,
    watchdog: tokio::task::JoinHandle<()>,
}

impl Drop for Response {
    fn drop(&mut self) {
        self.watchdog.abort();
        self.active.lock().expect("audio response poisoned").take();
    }
}

impl Response {
    async fn next(self) -> Result<Option<(Bytes, Self)>, std::io::Error> {
        let mut active = self.active.lock().expect("audio response poisoned");
        if Instant::now() >= self.deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "audio download expired",
            ));
        }
        let Some((bytes, _)) = active.as_mut() else {
            return Ok(None);
        };
        if bytes.is_empty() {
            active.take();
            return Ok(None);
        }
        let chunk = bytes.split_to(bytes.len().min(16 * 1024));
        drop(active);
        Ok(Some((chunk, self)))
    }
}

pub(super) fn body(bytes: Vec<u8>, permit: Permit) -> Body {
    let deadline = Instant::now() + Duration::from_secs(60);
    let active = Arc::new(Mutex::new(Some((Bytes::from(bytes), permit))));
    let watched = active.clone();
    let watchdog = tokio::spawn(async move {
        sleep_until(deadline).await;
        watched.lock().expect("audio response poisoned").take();
    });
    Body::from_stream(futures_util::stream::try_unfold(
        Response {
            active,
            deadline,
            watchdog,
        },
        Response::next,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_stalled_body_holds_its_share_until_disconnect_or_deadline() {
        let downloads = Downloads::default();
        let org = Uuid::new_v4();
        let first = body(vec![1], downloads.reserve(org).unwrap());
        let second = body(vec![2], downloads.reserve(org).unwrap());
        assert!(downloads.reserve(org).is_none());
        assert!(downloads.reserve(Uuid::new_v4()).is_some());
        drop(first);
        let third = downloads.reserve(org).unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert!(downloads.reserve(org).is_some());
        drop((second, third));
    }

    #[test]
    fn a_process_admits_at_most_eight_downloads() {
        let downloads = Downloads::default();
        let permits: Vec<_> = (0..8)
            .map(|_| downloads.reserve(Uuid::new_v4()).unwrap())
            .collect();
        assert!(downloads.reserve(Uuid::new_v4()).is_none());
        drop(permits);
        assert!(downloads.reserve(Uuid::new_v4()).is_some());
    }
}
