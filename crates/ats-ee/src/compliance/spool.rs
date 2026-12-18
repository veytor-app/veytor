use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::extensions::compliance::{ComplianceDocument, ComplianceError};

const BUFFER_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(super) struct Volume {
    directory: PathBuf,
    budget: u64,
    used: Mutex<u64>,
    download_timeout: Duration,
}

impl Volume {
    pub(super) fn new(directory: PathBuf, budget: u64, download_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            directory,
            budget,
            used: Mutex::new(0),
            download_timeout,
        })
    }
}

#[derive(Debug)]
struct Reservation {
    volume: Arc<Volume>,
    bytes: u64,
}

impl Reservation {
    fn reserve(&mut self, bytes: u64) -> Result<(), ComplianceError> {
        let mut used = self.volume.used.lock().expect("spool budget poisoned");
        *used = used
            .checked_add(bytes)
            .filter(|sum| *sum <= self.volume.budget)
            .ok_or(ComplianceError::Capacity)?;
        self.bytes += bytes;
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        *self.volume.used.lock().expect("spool budget poisoned") -= self.bytes;
    }
}

struct Spool {
    file: File,
    reservation: Reservation,
}

impl Spool {
    fn open(volume: Arc<Volume>) -> Result<Self, ComplianceError> {
        let file =
            tempfile::tempfile_in(&volume.directory).map_err(|_| ComplianceError::Capacity)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|_| ComplianceError::Capacity)?;
        }
        Ok(Self {
            file,
            reservation: Reservation { volume, bytes: 0 },
        })
    }

    fn finish(mut self) -> Result<ComplianceDocument, ComplianceError> {
        self.file.seek(SeekFrom::Start(0))?;
        Ok(ComplianceDocument::new(
            self.file,
            self.reservation.bytes,
            self.reservation.volume.download_timeout,
            self.reservation,
        ))
    }
}

pub(super) struct ExportWriter {
    spool: Option<Spool>,
    buffer: Vec<u8>,
}

impl ExportWriter {
    pub(super) async fn open(volume: Arc<Volume>) -> Result<Self, ComplianceError> {
        let spool = tokio::task::spawn_blocking(move || Spool::open(volume))
            .await
            .map_err(io::Error::other)??;
        Ok(Self {
            spool: Some(spool),
            buffer: Vec::with_capacity(BUFFER_BYTES),
        })
    }

    pub(super) async fn write_all(&mut self, mut bytes: &[u8]) -> Result<(), ComplianceError> {
        while !bytes.is_empty() {
            let (fill, rest) = bytes.split_at(bytes.len().min(BUFFER_BYTES - self.buffer.len()));
            self.buffer.extend_from_slice(fill);
            bytes = rest;
            if self.buffer.len() == BUFFER_BYTES {
                self.flush().await?;
            }
        }
        Ok(())
    }

    pub(super) async fn flush(&mut self) -> Result<(), ComplianceError> {
        let mut buffer = std::mem::take(&mut self.buffer);
        let mut spool = self.spool.take().expect("export spool is open");
        // A cancelled write can still be running. It owns both the file and reservation.
        let (spool, buffer) = tokio::task::spawn_blocking(move || {
            spool.reservation.reserve(buffer.len() as u64)?;
            spool.file.write_all(&buffer).map_err(storage_error)?;
            buffer.clear();
            Ok::<_, ComplianceError>((spool, buffer))
        })
        .await
        .map_err(io::Error::other)??;
        self.spool = Some(spool);
        self.buffer = buffer;
        Ok(())
    }

    pub(super) async fn finish(mut self) -> Result<ComplianceDocument, ComplianceError> {
        if !self.buffer.is_empty() {
            self.flush().await?;
        }
        let spool = self.spool.take().expect("export spool is open");
        tokio::task::spawn_blocking(move || spool.finish())
            .await
            .map_err(io::Error::other)?
    }
}

fn storage_error(error: io::Error) -> ComplianceError {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => ComplianceError::Capacity,
        _ => error.into(),
    }
}
