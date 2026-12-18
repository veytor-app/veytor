//! Releases completed compliance exports at a fixed deadline, even with an unpolled body.

use std::io::{self, Read};
use std::sync::{Arc, Mutex};

use ats_core::extensions::compliance::ComplianceDocument;
use axum::body::{Body, Bytes};
use tokio::sync::OwnedSemaphorePermit;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

const CHUNK_BYTES: u64 = 16 * 1024;

struct ActiveDownload {
    document: Option<ComplianceDocument>,
    _admission: OwnedSemaphorePermit,
}

struct Download {
    active: Arc<Mutex<Option<ActiveDownload>>>,
    watchdog: JoinHandle<()>,
    deadline: Instant,
    remaining: u64,
}

impl Download {
    fn new(document: ComplianceDocument, admission: OwnedSemaphorePermit) -> Self {
        let deadline = Instant::now() + document.download_timeout;
        let remaining = document.byte_len;
        let active = Arc::new(Mutex::new(Some(ActiveDownload {
            document: Some(document),
            _admission: admission,
        })));
        let watched = Arc::clone(&active);
        let watchdog = tokio::spawn(async move {
            sleep_until(deadline).await;
            watched.lock().expect("download state poisoned").take();
        });
        Self {
            active,
            watchdog,
            deadline,
            remaining,
        }
    }

    async fn next(mut self) -> io::Result<Option<(Bytes, Self)>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        if Instant::now() >= self.deadline {
            return Err(download_expired());
        }
        let mut document = self
            .active
            .lock()
            .expect("download state poisoned")
            .as_mut()
            .and_then(|active| active.document.take())
            .ok_or_else(download_expired)?;
        let length = self.remaining.min(CHUNK_BYTES) as usize;
        // Move the file and its reservation into the blocking task. If a deadline or a
        // disconnect interrupts the read, the reservation stays charged until the file closes.
        let read = tokio::task::spawn_blocking(move || {
            let mut bytes = vec![0; length];
            document.file.read_exact(&mut bytes)?;
            Ok::<_, io::Error>((Bytes::from(bytes), document))
        });
        let (bytes, document) = tokio::time::timeout_at(self.deadline, read)
            .await
            .map_err(|_| download_expired())?
            .map_err(io::Error::other)??;

        self.remaining -= length as u64;
        {
            let mut active = self.active.lock().expect("download state poisoned");
            if Instant::now() >= self.deadline {
                return Err(download_expired());
            }
            if self.remaining == 0 {
                drop(document);
                active.take();
            } else {
                active.as_mut().ok_or_else(download_expired)?.document = Some(document);
            }
        }
        Ok(Some((bytes, self)))
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        self.watchdog.abort();
        self.active.lock().expect("download state poisoned").take();
    }
}

fn download_expired() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "compliance export download expired",
    )
}

pub(super) fn body(document: ComplianceDocument, admission: OwnedSemaphorePermit) -> Body {
    Body::from_stream(futures_util::stream::try_unfold(
        Download::new(document, admission),
        Download::next,
    ))
}
