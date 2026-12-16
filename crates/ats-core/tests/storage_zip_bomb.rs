//! Spec §6 S3, AC 6: a ZIP whose central directory claims entries totalling more than 1 GiB
//! uncompressed is classified from the central directory alone, without decompressing it and
//! without a large allocation.
//!
//! This test is alone in its binary on purpose: it installs a counting global allocator, and
//! measures the peak allocation while the archive is classified and stored.
//!
//! The allocator is process-wide, but only measured threads are counted: the test thread while
//! a measurement runs, and every thread of the runtime that runs the measured store calls (its
//! blocking pool does the file I/O). The harness, and any other thread of the process, can
//! allocate at any time without moving the peak.

mod storage_support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, Ordering};

use ats_core::storage::{ContentKind, DEFAULT_MAX_OBJECT_BYTES};
use storage_support::{Backend, DOCX, LYING_DOCX};

thread_local! {
    /// Whether this thread's allocations are counted. Constant-initialised and without a
    /// destructor, so reading it never allocates, also while the thread exits.
    static MEASURED: Cell<bool> = const { Cell::new(false) };
}

fn measured() -> bool {
    MEASURED.try_with(Cell::get).unwrap_or(false)
}

/// Counts the bytes measured threads currently hold, and the peak since the last reset.
/// Signed: a measured thread may free memory that was allocated before the reset, or by a
/// thread that is not measured, which only lowers the count.
struct Counting;

static CURRENT: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && measured() {
            let size = layout.size() as isize;
            let now = CURRENT.fetch_add(size, Ordering::SeqCst) + size;
            PEAK.fetch_max(now, Ordering::SeqCst);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        if measured() {
            CURRENT.fetch_sub(layout.size() as isize, Ordering::SeqCst);
        }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `work` on this thread, counting this thread's allocations and those of the threads
/// marked as measured, and returns its result with the peak bytes they held at once.
fn peak_allocation<T>(work: impl FnOnce() -> T) -> (T, usize) {
    CURRENT.store(0, Ordering::SeqCst);
    PEAK.store(0, Ordering::SeqCst);
    MEASURED.set(true);
    let out = work();
    MEASURED.set(false);
    let peak = usize::try_from(PEAK.load(Ordering::SeqCst)).expect("the peak starts at zero");
    (out, peak)
}

/// Far below the 1 GiB the archive claims, and below any test memory limit.
const BUDGET: usize = 1024 * 1024;

/// The uncompressed sizes the central directory declares, read independently of the store.
fn declared_uncompressed_total(zip: &[u8]) -> u64 {
    let mut total = 0;
    let mut at = 0;
    while let Some(found) = zip[at..].windows(4).position(|w| w == b"PK\x01\x02") {
        let header = at + found;
        total += u64::from(u32::from_le_bytes(
            zip[header + 24..header + 28].try_into().unwrap(),
        ));
        at = header + 4;
    }
    total
}

#[test]
fn a_lying_archive_is_classified_and_stored_without_decompressing_it() {
    assert!(declared_uncompressed_total(LYING_DOCX) > 1024 * 1024 * 1024);
    assert_eq!(
        LYING_DOCX.len(),
        DOCX.len(),
        "the sizes are the only change"
    );

    let (kind, peak) = peak_allocation(|| ContentKind::detect(LYING_DOCX));

    assert_eq!(kind, Some(ContentKind::Docx));
    assert_eq!(peak, 0, "detection allocates nothing");

    // Storing and reading it back stays within a small budget too. The runtime's own threads
    // (the blocking pool that does the file I/O) are measured: they run only the measured
    // calls. It is built before the measurement, so its setup is not counted.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(|| MEASURED.set(true))
        .build()
        .unwrap();
    let backend = Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let key = backend.unique_key();
    let ((stored, content), peak) = peak_allocation(|| {
        runtime.block_on(async {
            let stored = backend
                .store()
                .put(&key, LYING_DOCX, ContentKind::Docx)
                .await
                .expect("classified as a Word document from its central directory");
            (stored, backend.store().get(&key).await.expect("get"))
        })
    });

    assert_eq!(stored.size_bytes, LYING_DOCX.len() as u64);
    assert_eq!(content.bytes, LYING_DOCX);
    assert!(peak < BUDGET, "peak allocation {peak} bytes");
}
