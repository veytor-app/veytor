//! The admission of a request to a bounded gate, before it takes a pool connection.

use std::{sync::Arc, time::Duration};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::ApiError;

/// A free permit of `gate` at once. With none free, the caller takes one of the `places` and
/// waits at most `wait`; with no place left either, it is refused at once. The place is free
/// again when this returns or is dropped, as it is when the client disconnects. Nothing here
/// reads the request, so the answer is the same for every account.
pub(crate) async fn wait_for_permit(
    gate: &Arc<Semaphore>,
    places: &Semaphore,
    wait: Duration,
) -> Result<OwnedSemaphorePermit, ApiError> {
    if let Ok(permit) = gate.clone().try_acquire_owned() {
        return Ok(permit);
    }
    let _place = places
        .try_acquire()
        .map_err(ApiError::service_unavailable)?;
    tokio::time::timeout(wait, gate.clone().acquire_owned())
        .await
        .map_err(ApiError::service_unavailable)?
        .map_err(ApiError::service_unavailable)
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant;

    use super::*;

    const WAIT: Duration = Duration::from_secs(2);

    fn waiter(
        gate: &Arc<Semaphore>,
        places: &Arc<Semaphore>,
    ) -> tokio::task::JoinHandle<Result<OwnedSemaphorePermit, ApiError>> {
        let (gate, places) = (gate.clone(), places.clone());
        tokio::spawn(async move { wait_for_permit(&gate, &places, WAIT).await })
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_request_takes_the_permit_that_comes_back_in_time() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let held = gate.clone().try_acquire_owned().unwrap();
        let waiting = waiter(&gate, &places);
        tokio::task::yield_now().await;
        tokio::time::advance(WAIT - Duration::from_millis(1)).await;
        assert!(!waiting.is_finished());
        drop(held);
        let permit = waiting.await.unwrap();
        assert!(permit.is_ok());
        assert_eq!(places.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_ends_after_its_bound_and_gives_the_place_back() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let _held = gate.clone().try_acquire_owned().unwrap();
        let started = Instant::now();
        let refused = wait_for_permit(&gate, &places, WAIT).await;
        assert!(matches!(refused, Err(ApiError::ServiceUnavailable(_))));
        assert_eq!(started.elapsed(), WAIT);
        assert_eq!(places.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_with_no_free_place_is_refused_at_once() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let _held = gate.clone().try_acquire_owned().unwrap();
        let waiting = waiter(&gate, &places);
        tokio::task::yield_now().await;
        let started = Instant::now();
        let refused = wait_for_permit(&gate, &places, WAIT).await;
        assert!(matches!(refused, Err(ApiError::ServiceUnavailable(_))));
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(!waiting.is_finished());
        waiting.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_wait_gives_its_place_back() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let _held = gate.clone().try_acquire_owned().unwrap();
        let waiting = waiter(&gate, &places);
        tokio::task::yield_now().await;
        assert_eq!(places.available_permits(), 0);
        waiting.abort();
        assert!(
            waiting
                .await
                .err()
                .is_some_and(|error| error.is_cancelled())
        );
        assert_eq!(places.available_permits(), 1);
    }
}
