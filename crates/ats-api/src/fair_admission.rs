//! A gate whose waiting requests share its permits fairly between keys, the organizations.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit, oneshot};

/// Why the gate refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Every waiting place was taken, or every place its key may take.
    NoWaitingPlace,
    /// No permit came back within the wait.
    WaitEnded,
}

impl Refusal {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NoWaitingPlace => "no_waiting_place",
            Self::WaitEnded => "wait_ended",
        }
    }
}

/// The keys take turns for a permit that comes back, and the requests of one key are served in
/// the order they came. No key is limited in the permits it holds, so a lone key has them all.
///
/// Only the request whose turn it is waits on `permits`; the others wait for their turn.
pub(crate) struct FairGate<K> {
    permits: Arc<Semaphore>,
    places: Arc<Semaphore>,
    places_per_key: usize,
    line: Mutex<Line<K>>,
}

struct Line<K> {
    queues: HashMap<K, Queue>,
    /// The keys with a request that waits for its turn, the next one first. The key that has
    /// the turn now is not among them.
    turns: VecDeque<K>,
    /// The request whose turn it is.
    head: Option<(K, u64)>,
    next_id: u64,
}

#[derive(Default)]
struct Queue {
    /// The places the key holds: its requests in `waiting`, and the head.
    places: usize,
    waiting: VecDeque<(u64, oneshot::Sender<()>)>,
}

enum Arrival<'a, K: Clone + Eq + Hash> {
    Admitted(OwnedSemaphorePermit),
    Waiting(oneshot::Receiver<()>, Place<'a, K>),
}

/// A waiting place. Dropping it leaves the line and passes on a turn it has, also when the
/// client disconnects.
struct Place<'a, K: Clone + Eq + Hash> {
    gate: &'a FairGate<K>,
    key: K,
    id: u64,
    _place: SemaphorePermit<'a>,
}

impl<K: Clone + Eq + Hash> FairGate<K> {
    pub(crate) fn new(permits: usize, places: usize, places_per_key: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(permits)),
            places: Arc::new(Semaphore::new(places)),
            places_per_key,
            line: Mutex::new(Line {
                queues: HashMap::new(),
                turns: VecDeque::new(),
                head: None,
                next_id: 0,
            }),
        }
    }

    pub(crate) fn permits(&self) -> Arc<Semaphore> {
        self.permits.clone()
    }

    pub(crate) fn places(&self) -> Arc<Semaphore> {
        self.places.clone()
    }

    /// A free permit at once, when no request waits. Otherwise the request takes a waiting
    /// place and waits at most `wait`.
    pub(crate) async fn enter(
        &self,
        key: K,
        wait: Duration,
    ) -> Result<OwnedSemaphorePermit, Refusal> {
        // `_place` is dropped after the permit is taken, which passes the turn on.
        let (turn, _place) = match self.arrive(key)? {
            Arrival::Admitted(permit) => return Ok(permit),
            Arrival::Waiting(turn, place) => (turn, place),
        };
        tokio::time::timeout(wait, async {
            turn.await.ok()?;
            self.permits.clone().acquire_owned().await.ok()
        })
        .await
        .ok()
        .flatten()
        .ok_or(Refusal::WaitEnded)
    }

    fn arrive(&self, key: K) -> Result<Arrival<'_, K>, Refusal> {
        let mut line = self.line();
        if line.head.is_none()
            && let Ok(permit) = self.permits.clone().try_acquire_owned()
        {
            return Ok(Arrival::Admitted(permit));
        }
        let held = line.queues.get(&key).map_or(0, |queue| queue.places);
        if held >= self.places_per_key {
            return Err(Refusal::NoWaitingPlace);
        }
        let place = self
            .places
            .try_acquire()
            .map_err(|_| Refusal::NoWaitingPlace)?;
        let has_turn = line.head.as_ref().is_some_and(|(head, _)| *head == key);
        let id = line.next_id;
        line.next_id += 1;
        let (grant, turn) = oneshot::channel();
        let queue = line.queues.entry(key.clone()).or_default();
        queue.places += 1;
        let first = queue.waiting.is_empty();
        queue.waiting.push_back((id, grant));
        if first && !has_turn {
            line.turns.push_back(key.clone());
        }
        line.grant_turn();
        let place = Place {
            gate: self,
            key,
            id,
            _place: place,
        };
        Ok(Arrival::Waiting(turn, place))
    }

    fn line(&self) -> MutexGuard<'_, Line<K>> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K: Clone + Eq + Hash> Line<K> {
    /// Gives a free turn to the oldest request of the next key.
    fn grant_turn(&mut self) {
        if self.head.is_some() {
            return;
        }
        let Some(key) = self.turns.pop_front() else {
            return;
        };
        if let Some((id, grant)) = self
            .queues
            .get_mut(&key)
            .and_then(|queue| queue.waiting.pop_front())
        {
            self.head = Some((key, id));
            // A request that is gone passes the turn on when its place is dropped.
            let _ = grant.send(());
        }
    }
}

impl<K: Clone + Eq + Hash> Drop for Place<'_, K> {
    fn drop(&mut self) {
        let mut line = self.gate.line();
        let had_turn = line.head.as_ref().is_some_and(|(_, id)| *id == self.id);
        if had_turn {
            line.head = None;
        }
        let Some(queue) = line.queues.get_mut(&self.key) else {
            return;
        };
        queue.places -= 1;
        queue.waiting.retain(|(id, _)| *id != self.id);
        let (waits, unused) = (!queue.waiting.is_empty(), queue.places == 0);
        if unused {
            line.queues.remove(&self.key);
        }
        if had_turn && waits {
            // Behind every key that waits, so the keys take turns.
            line.turns.push_back(self.key.clone());
        } else if !waits {
            line.turns.retain(|key| *key != self.key);
        }
        line.grant_turn();
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    type Gate = Arc<FairGate<char>>;
    type Served = mpsc::UnboundedSender<&'static str>;

    /// Sends a request and returns when it waits. It gives its permit back once it is served.
    async fn queue(gate: &Gate, key: char, name: &'static str, served: &Served) -> JoinHandle<()> {
        let free = gate.places.available_permits();
        let (gate_of_task, served) = (gate.clone(), served.clone());
        let request = tokio::spawn(async move {
            let _permit = gate_of_task.enter(key, WAIT).await.expect("a permit");
            served.send(name).expect("the test reads");
        });
        while gate.places.available_permits() == free {
            tokio::task::yield_now().await;
        }
        request
    }

    async fn order(mut served: mpsc::UnboundedReceiver<&'static str>) -> Vec<&'static str> {
        let mut names = Vec::new();
        while let Some(name) = served.recv().await {
            names.push(name);
        }
        names
    }

    #[tokio::test(start_paused = true)]
    async fn the_keys_take_turns_and_each_key_is_served_in_order() {
        let gate: Gate = Arc::new(FairGate::new(1, 8, 8));
        let held = gate.permits().try_acquire_owned().expect("an idle gate");
        let (served, names) = mpsc::unbounded_channel();
        for (key, name) in [
            ('a', "a1"),
            ('a', "a2"),
            ('a', "a3"),
            ('b', "b1"),
            ('b', "b2"),
            ('c', "c1"),
        ] {
            queue(&gate, key, name, &served).await;
        }
        drop((served, held));

        assert_eq!(order(names).await, ["a1", "b1", "c1", "a2", "b2", "a3"]);
    }

    #[tokio::test]
    async fn a_lone_key_has_every_permit() {
        let gate: Gate = Arc::new(FairGate::new(2, 8, 1));
        let first = gate.enter('a', WAIT).await;
        let second = gate.enter('a', WAIT).await;

        assert!(first.is_ok() && second.is_ok());
        assert_eq!(gate.places.available_permits(), 8);
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_takes_only_its_places_and_a_full_line_takes_no_key() {
        let gate: Gate = Arc::new(FairGate::new(1, 3, 2));
        let _held = gate.permits().try_acquire_owned().expect("an idle gate");
        let (served, _names) = mpsc::unbounded_channel();
        queue(&gate, 'a', "a1", &served).await;
        queue(&gate, 'a', "a2", &served).await;
        assert_eq!(
            gate.enter('a', WAIT).await.err(),
            Some(Refusal::NoWaitingPlace)
        );
        queue(&gate, 'b', "b1", &served).await;

        assert_eq!(
            gate.enter('c', WAIT).await.err(),
            Some(Refusal::NoWaitingPlace)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_leaves_passes_its_turn_on_and_frees_its_place() {
        let gate: Gate = Arc::new(FairGate::new(1, 8, 8));
        let held = gate.permits().try_acquire_owned().expect("an idle gate");
        let (served, names) = mpsc::unbounded_channel();
        let head = queue(&gate, 'a', "a1", &served).await;
        let behind = queue(&gate, 'a', "a2", &served).await;
        queue(&gate, 'b', "b1", &served).await;
        queue(&gate, 'a', "a3", &served).await;
        for gone in [behind, head] {
            gone.abort();
            assert!(gone.await.expect_err("aborted").is_cancelled());
        }
        drop((served, held));

        assert_eq!(order(names).await, ["b1", "a3"]);
        assert_eq!(gate.places.available_permits(), 8);
        assert!(gate.line().queues.is_empty() && gate.line().turns.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_whose_wait_ends_leaves_the_line_empty() {
        let gate: Gate = Arc::new(FairGate::new(1, 8, 8));
        let _held = gate.permits().try_acquire_owned().expect("an idle gate");

        let (first, second) = tokio::join!(gate.enter('a', WAIT), gate.enter('b', WAIT));

        assert_eq!(first.err(), Some(Refusal::WaitEnded));
        assert_eq!(second.err(), Some(Refusal::WaitEnded));
        assert_eq!(gate.places.available_permits(), 8);
        assert!(gate.line().head.is_none() && gate.line().queues.is_empty());
    }
}
