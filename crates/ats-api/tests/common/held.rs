//! A password hasher that stops a request between its verification and its write.

use std::sync::{Mutex, mpsc};

use ats_core::auth::password::{Argon2Passwords, HashingFailed, PasswordHasher, Verification};

/// Argon2id with a gate: the first verification, once done, reports that it was reached and
/// waits until the test releases it. Later verifications pass straight through.
#[derive(Debug)]
pub struct HeldVerification {
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl HeldVerification {
    pub fn new(reached: mpsc::Sender<()>, release: mpsc::Receiver<()>) -> Self {
        Self {
            gate: Mutex::new(Some((reached, release))),
        }
    }
}

impl PasswordHasher for HeldVerification {
    fn hash(&self, password: &str) -> Result<String, HashingFailed> {
        Argon2Passwords::new().hash(password)
    }

    fn verify(&self, password: &str, stored: Option<&str>) -> Verification {
        let verification = Argon2Passwords::new().verify(password, stored);
        let gate = self.gate.lock().unwrap().take();
        if let Some((reached, release)) = gate {
            reached.send(()).unwrap();
            release.recv().unwrap();
        }
        verification
    }
}
