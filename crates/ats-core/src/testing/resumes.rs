//! The resume job producer of tests: it records what a transaction enqueued.

use std::sync::{Arc, Mutex};

use sqlx::PgConnection;

use crate::queue::{Enqueued, ParseResumeInput, PurgeAiDerivedInput, ResumeQueue};

/// Records every enqueue, without a queue. A rolled-back transaction is not taken back.
#[derive(Debug, Clone, Default)]
pub struct RecordingResumeQueue {
    parses: Arc<Mutex<Vec<ParseResumeInput>>>,
    purges: Arc<Mutex<Vec<PurgeAiDerivedInput>>>,
}

impl RecordingResumeQueue {
    /// Takes the parses enqueued since the last call.
    pub fn take_parses(&self) -> Vec<ParseResumeInput> {
        std::mem::take(&mut self.parses.lock().expect("the parses"))
    }

    /// Takes the purges enqueued since the last call.
    pub fn take_purges(&self) -> Vec<PurgeAiDerivedInput> {
        std::mem::take(&mut self.purges.lock().expect("the purges"))
    }
}

impl ResumeQueue for RecordingResumeQueue {
    fn parse<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a ParseResumeInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.parses.lock().expect("the parses").push(*input);
            Ok(())
        })
    }

    fn purge<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a PurgeAiDerivedInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.purges.lock().expect("the purges").push(*input);
            Ok(())
        })
    }
}
