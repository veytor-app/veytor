//! Bounded recovery passes. A pass reads due rows in pages, oldest first, and stops
//! after its time budget. The cursor lets the next pass continue behind the rows
//! already seen, so a row that stays due cannot keep later ones waiting.

use std::time::{Duration, Instant};

use uuid::Uuid;

/// The last row a pass saw, as its ordering time in microseconds and its ID.
pub type Cursor = Option<(i64, Uuid)>;

#[derive(Debug, Clone, Copy)]
pub struct Pace {
    pub page: usize,
    pub budget: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            page: 100,
            budget: Duration::from_secs(30),
        }
    }
}

pub(super) struct Pass<'c> {
    cursor: &'c mut Cursor,
    pace: Pace,
    started: Instant,
    handled: bool,
}

impl<'c> Pass<'c> {
    pub(super) fn new(cursor: &'c mut Cursor, pace: Pace) -> Self {
        Self {
            cursor,
            pace,
            started: Instant::now(),
            handled: false,
        }
    }

    /// The time and ID the next page starts behind.
    pub(super) fn after(&self) -> (Option<i64>, Option<Uuid>) {
        (*self.cursor).unzip()
    }

    pub(super) fn limit(&self) -> i64 {
        i64::try_from(self.pace.page).unwrap_or(i64::MAX)
    }

    /// Every pass handles at least one row, however small the budget.
    pub(super) fn spent(&self) -> bool {
        self.handled && self.started.elapsed() >= self.pace.budget
    }

    /// Moves past a row before its result is known: a failed, locked or waiting row
    /// is seen again only when the pass starts over.
    pub(super) fn advance(&mut self, at: i64, id: Uuid) {
        *self.cursor = Some((at, id));
        self.handled = true;
    }

    /// Records the end of a page. Returns whether the pass has more rows to read.
    pub(super) fn turn(&mut self, rows: usize) -> bool {
        // The cursor was already at the end: start over instead of doing nothing.
        let wrap = rows == 0 && !self.handled && self.cursor.is_some();
        if rows < self.pace.page {
            *self.cursor = None;
            return wrap;
        }
        !self.spent()
    }
}
