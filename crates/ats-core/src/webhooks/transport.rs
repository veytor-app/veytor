//! The seam between the dispatcher and the network (ADR 0020 B4). The real adapter is in
//! `ats-workers`; [`RecordingWebhookTransport`] is the in-repo double.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use super::settings::Target;

/// One prepared attempt. It holds no secret: the body is already signed.
#[derive(Debug, Clone)]
pub struct Attempt {
    pub target: Target,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
    /// From name resolution to the end of the response.
    pub budget: Duration,
}

/// Why no response was received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    Timeout,
    Connect,
    Dns,
    BlockedAddress,
    Tls,
}

impl SendError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Connect => "connect",
            Self::Dns => "dns",
            Self::BlockedAddress => "blocked_address",
            Self::Tls => "tls",
        }
    }
}

/// How an attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Response {
        status: u16,
        retry_after: Option<String>,
    },
    Failed(SendError),
    /// Admission refused: nothing was written to the connection.
    NotAdmitted,
}

/// The last question before the request is written, asked once the connection is set up.
pub trait Admission: Send + Sync {
    fn admit<'a>(&'a self) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

pub trait WebhookTransport: Send + Sync {
    fn send<'a>(
        &'a self,
        attempt: &'a Attempt,
        admission: &'a dyn Admission,
    ) -> Pin<Box<dyn Future<Output = Outcome> + Send + 'a>>;
}

#[cfg(feature = "test-support")]
pub use recording::RecordingWebhookTransport;

#[cfg(feature = "test-support")]
mod recording {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use super::*;

    type Hook = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

    #[derive(Default)]
    struct State {
        script: VecDeque<Outcome>,
        sent: Vec<Attempt>,
    }

    /// Answers with scripted outcomes (`200` once the script is used up) and keeps every attempt
    /// that was admitted, so written.
    #[derive(Default)]
    pub struct RecordingWebhookTransport {
        state: Mutex<State>,
        before_admission: Mutex<Option<Hook>>,
        after_admission: Mutex<Option<Hook>>,
    }

    impl RecordingWebhookTransport {
        pub fn script(&self, outcome: Outcome) {
            self.state.lock().unwrap().script.push_back(outcome);
        }

        pub fn status(&self, status: u16) {
            self.script(Outcome::Response {
                status,
                retry_after: None,
            });
        }

        pub fn sent(&self) -> Vec<Attempt> {
            self.state.lock().unwrap().sent.clone()
        }

        /// Runs `hook` once, after the connection would be set up and before admission.
        pub fn before_admission<F, Fut>(&self, hook: F)
        where
            F: Fn() -> Fut + Send + Sync + 'static,
            Fut: Future<Output = ()> + Send + 'static,
        {
            *self.before_admission.lock().unwrap() = Some(Arc::new(move || Box::pin(hook())));
        }

        /// Runs `hook` once, after admission and before the answer.
        pub fn after_admission<F, Fut>(&self, hook: F)
        where
            F: Fn() -> Fut + Send + Sync + 'static,
            Fut: Future<Output = ()> + Send + 'static,
        {
            *self.after_admission.lock().unwrap() = Some(Arc::new(move || Box::pin(hook())));
        }
    }

    impl WebhookTransport for RecordingWebhookTransport {
        fn send<'a>(
            &'a self,
            attempt: &'a Attempt,
            admission: &'a dyn Admission,
        ) -> Pin<Box<dyn Future<Output = Outcome> + Send + 'a>> {
            Box::pin(async move {
                let hook = self.before_admission.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook().await;
                }
                if !admission.admit().await {
                    return Outcome::NotAdmitted;
                }
                let hook = self.after_admission.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook().await;
                }
                let mut state = self.state.lock().unwrap();
                state.sent.push(attempt.clone());
                state.script.pop_front().unwrap_or(Outcome::Response {
                    status: 200,
                    retry_after: None,
                })
            })
        }
    }
}
