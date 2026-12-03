//! Priority admission in front of the engine (HANDOFF.md Phase 1 item 2).
//!
//! llama-server serves each model from its own router child with a fixed number of slots
//! (`--parallel`, 4 by default on b12774; F-10/F-25) and queues extra requests FIFO. Aether keeps
//! that queue on its side instead, so it can order it: one gate per model, `capacity` = the
//! model's slot count. Waiting requests are served interactive > agent > batch, FIFO within a
//! class, and a new request never overtakes a waiting one of the same or higher class.
//! `reserve_interactive` slots are kept free of agent/batch work, so an interactive request
//! usually starts at once; without a reserve it starts at the next slot turnover.
//!
//! Locking: one std `Mutex` over all gates, held only for bookkeeping, never across `.await`.
//! A waiter gets its [`Permit`] through a oneshot channel; a cancelled waiter (client gone)
//! is skipped. Dropping a `Permit` frees the slot and admits the next waiter.

use crate::clients::Priority;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Slots per model until the real count is discovered (b12774 default: 4).
    pub default_slots: u32,
    /// Slots per model that agent/batch requests may not use. Clamped to `capacity - 1`.
    pub reserve_interactive: u32,
    /// How long a request may wait for a slot before it gets 503.
    pub queue_timeout: Duration,
    /// Ask the engine for each loaded model's slot count (`/slots?model=`).
    pub discover_slots: bool,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        SchedulerConfig {
            default_slots: 4,
            reserve_interactive: 1,
            queue_timeout: Duration::from_secs(600),
            discover_slots: true,
        }
    }
}

fn rank(p: Priority) -> u8 {
    match p {
        Priority::Interactive => 0,
        Priority::Agent => 1,
        Priority::Batch => 2,
    }
}

struct Waiter {
    seq: u64,
    tx: oneshot::Sender<Permit>,
}

struct Gate {
    capacity: u32,
    /// Capacity came from the engine, not the default.
    discovered: bool,
    /// Per-slot context size from the engine (F-38), for `near_context_limit`.
    n_ctx: Option<u32>,
    last_discovery: Option<Instant>,
    in_use: u32,
    in_use_low: u32, // agent + batch
    /// One FIFO per class, indexed by `rank`.
    queues: [VecDeque<Waiter>; 3],
}

impl Gate {
    fn new(capacity: u32) -> Self {
        Gate {
            capacity: capacity.max(1),
            discovered: false,
            n_ctx: None,
            last_discovery: None,
            in_use: 0,
            in_use_low: 0,
            queues: Default::default(),
        }
    }

    fn can_admit(&self, p: Priority, reserve: u32) -> bool {
        if self.in_use >= self.capacity {
            return false;
        }
        if p == Priority::Interactive {
            return true;
        }
        let reserve = reserve.min(self.capacity - 1);
        self.in_use_low < self.capacity - reserve
    }

    fn take(&mut self, p: Priority) {
        self.in_use += 1;
        if p != Priority::Interactive {
            self.in_use_low += 1;
        }
    }

    fn give_back(&mut self, p: Priority) {
        self.in_use = self.in_use.saturating_sub(1);
        if p != Priority::Interactive {
            self.in_use_low = self.in_use_low.saturating_sub(1);
        }
    }

    fn prune_cancelled(&mut self) {
        for q in &mut self.queues {
            q.retain(|w| !w.tx.is_closed());
        }
    }

    /// Is anyone of class `p` or higher still waiting?
    fn waiting_at_or_above(&self, p: Priority) -> bool {
        self.queues[..=rank(p) as usize].iter().any(|q| !q.is_empty())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GateStats {
    pub capacity: u32,
    pub discovered: bool,
    /// Per-slot context size, once the engine reported it.
    pub n_ctx: Option<u32>,
    pub in_use: u32,
    pub waiting: BTreeMap<&'static str, usize>,
}

struct Inner {
    cfg: SchedulerConfig,
    gates: Mutex<HashMap<String, Gate>>,
    seq: std::sync::atomic::AtomicU64,
    /// Set by `close()`; checked under the `gates` lock.
    closed: std::sync::atomic::AtomicBool,
    /// Wakes `closed()` futures.
    close_notify: tokio::sync::Notify,
}

#[derive(Clone)]
pub struct Scheduler(Arc<Inner>);

/// A held slot. Dropping it frees the slot.
pub struct Permit {
    sched: Scheduler,
    model: String,
    priority: Priority,
    armed: bool,
}

impl std::fmt::Debug for Permit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Permit")
            .field("model", &self.model)
            .field("priority", &self.priority)
            .finish()
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if self.armed {
            self.sched.release(&self.model, self.priority);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueueError {
    /// No slot within `queue_timeout`.
    Timeout,
    /// The daemon is shutting down; queued and new requests are refused.
    Closed,
}

impl Scheduler {
    pub fn new(cfg: SchedulerConfig) -> Self {
        Scheduler(Arc::new(Inner {
            cfg,
            gates: Mutex::new(HashMap::new()),
            seq: std::sync::atomic::AtomicU64::new(0),
            closed: std::sync::atomic::AtomicBool::new(false),
            close_notify: tokio::sync::Notify::new(),
        }))
    }

    pub fn config(&self) -> &SchedulerConfig {
        &self.0.cfg
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Gate>> {
        self.0.gates.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn permit(&self, model: &str, priority: Priority) -> Permit {
        Permit {
            sched: self.clone(),
            model: model.to_string(),
            priority,
            armed: true,
        }
    }

    /// Wait for a slot on `model`. Cancel-safe: dropping the future gives up the place in line.
    pub async fn acquire(&self, model: &str, priority: Priority) -> Result<Permit, QueueError> {
        let seq = self.0.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut rx = {
            let mut gates = self.lock();
            if self.is_closed() {
                return Err(QueueError::Closed);
            }
            let reserve = self.0.cfg.reserve_interactive;
            let g = gates
                .entry(model.to_string())
                .or_insert_with(|| Gate::new(self.0.cfg.default_slots));
            g.prune_cancelled();
            // `dispatch` leaves no admissible waiter behind, so `can_admit` alone already stops
            // barging; the queue check guards that invariant if dispatch ever changes.
            if !g.waiting_at_or_above(priority) && g.can_admit(priority, reserve) {
                g.take(priority);
                return Ok(self.permit(model, priority));
            }
            let (tx, rx) = oneshot::channel();
            g.queues[rank(priority) as usize].push_back(Waiter { seq, tx });
            rx
        };
        match tokio::time::timeout(self.0.cfg.queue_timeout, &mut rx).await {
            Ok(Ok(p)) => Ok(p),
            // Senders are dropped without a permit only by `close()`.
            Ok(Err(_)) => Err(QueueError::Closed),
            Err(_) => {
                let mut gates = self.lock();
                if let Some(g) = gates.get_mut(model) {
                    let q = &mut g.queues[rank(priority) as usize];
                    if let Some(i) = q.iter().position(|w| w.seq == seq) {
                        q.remove(i);
                        return Err(QueueError::Timeout);
                    }
                }
                drop(gates);
                // Granted between the timeout firing and taking the lock: keep it.
                rx.try_recv().map_err(|_| QueueError::Timeout)
            }
        }
    }

    fn release(&self, model: &str, priority: Priority) {
        let mut gates = self.lock();
        if let Some(g) = gates.get_mut(model) {
            g.give_back(priority);
            self.dispatch(model, g);
        }
    }

    /// Hand free slots to waiters, best class first. Called with the lock held.
    fn dispatch(&self, model: &str, g: &mut Gate) {
        if self.is_closed() {
            return;
        }
        let reserve = self.0.cfg.reserve_interactive;
        'outer: loop {
            for p in [Priority::Interactive, Priority::Agent, Priority::Batch] {
                if g.queues[rank(p) as usize].is_empty() || !g.can_admit(p, reserve) {
                    continue;
                }
                let w = g.queues[rank(p) as usize].pop_front().expect("non-empty");
                g.take(p);
                if let Err(mut lost) = w.tx.send(self.permit(model, p)) {
                    // Waiter is gone. Disarm so Drop doesn't re-enter the lock, give the slot back.
                    lost.armed = false;
                    g.give_back(p);
                }
                continue 'outer;
            }
            break;
        }
    }

    fn is_closed(&self) -> bool {
        self.0.closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stop admitting work: every queued request and every later `acquire` fails with
    /// `QueueError::Closed`. Requests that already hold a slot keep it and finish. Called on
    /// SIGTERM so graceful shutdown waits only for running requests, not for the queue.
    pub fn close(&self) {
        let mut gates = self.lock();
        self.0.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        for g in gates.values_mut() {
            for q in &mut g.queues {
                q.clear(); // dropping the senders wakes each waiter with an error
            }
        }
        drop(gates);
        self.0.close_notify.notify_waiters();
    }

    /// Resolves once `close()` has been called (daemon shutdown). Long-lived responses such as
    /// the SSE relay end on it, so graceful shutdown is not held open by them.
    pub async fn closed(&self) {
        loop {
            let n = self.0.close_notify.notified();
            tokio::pin!(n);
            n.as_mut().enable(); // register before checking, so a close in between is not missed
            if self.is_closed() {
                return;
            }
            n.await;
        }
    }

    /// Record a model's per-slot context size (from `/models` `meta.n_ctx` or an overflow error).
    pub fn set_n_ctx(&self, model: &str, n_ctx: u32) {
        let mut gates = self.lock();
        gates
            .entry(model.to_string())
            .or_insert_with(|| Gate::new(self.0.cfg.default_slots))
            .n_ctx = Some(n_ctx);
    }

    pub fn n_ctx(&self, model: &str) -> Option<u32> {
        self.lock().get(model).and_then(|g| g.n_ctx)
    }

    /// Set a model's real slot count (from the engine) and admit waiters if it grew.
    pub fn set_capacity(&self, model: &str, capacity: u32) {
        let mut gates = self.lock();
        let g = gates
            .entry(model.to_string())
            .or_insert_with(|| Gate::new(self.0.cfg.default_slots));
        g.capacity = capacity.max(1);
        g.discovered = true;
        self.dispatch(model, g);
    }

    /// Should the caller ask the engine for this model's slot count now? At most once a minute
    /// per model, and never again after it succeeded.
    pub fn wants_discovery(&self, model: &str) -> bool {
        if !self.0.cfg.discover_slots {
            return false;
        }
        let mut gates = self.lock();
        let Some(g) = gates.get_mut(model) else {
            return false;
        };
        if g.discovered || g.last_discovery.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return false;
        }
        g.last_discovery = Some(Instant::now());
        true
    }

    pub fn stats(&self) -> BTreeMap<String, GateStats> {
        let gates = self.lock();
        gates
            .iter()
            .map(|(m, g)| {
                let waiting = [Priority::Interactive, Priority::Agent, Priority::Batch]
                    .into_iter()
                    .map(|p| {
                        let n = g.queues[rank(p) as usize].iter().filter(|w| !w.tx.is_closed()).count();
                        (p.as_str(), n)
                    })
                    .collect();
                (
                    m.clone(),
                    GateStats {
                        capacity: g.capacity,
                        discovered: g.discovered,
                        n_ctx: g.n_ctx,
                        in_use: g.in_use,
                        waiting,
                    },
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Priority::*;

    fn sched(slots: u32, reserve: u32) -> Scheduler {
        Scheduler::new(SchedulerConfig {
            default_slots: slots,
            reserve_interactive: reserve,
            queue_timeout: Duration::from_secs(5),
            discover_slots: true,
        })
    }

    async fn pending(s: &Scheduler, p: Priority) -> tokio::task::JoinHandle<Permit> {
        let s2 = s.clone();
        let h = tokio::spawn(async move { s2.acquire("m", p).await.unwrap() });
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        h
    }

    #[tokio::test]
    async fn cancelled_waiter_is_skipped_and_slot_not_leaked() {
        let s = sched(1, 0);
        let held = s.acquire("m", Agent).await.unwrap();
        let gone = pending(&s, Interactive).await;
        let next = pending(&s, Agent).await;
        gone.abort();
        let _ = gone.await;
        drop(held);
        let p = next.await.unwrap();
        assert_eq!(s.stats()["m"].in_use, 1);
        drop(p);
        let st = &s.stats()["m"];
        assert_eq!((st.in_use, st.waiting.values().sum::<usize>()), (0, 0));
    }

    #[tokio::test]
    async fn capacity_one_ignores_reserve() {
        let s = sched(1, 1);
        let p = s.acquire("m", Batch).await.unwrap();
        assert_eq!(s.stats()["m"].in_use, 1);
        drop(p);
    }

    #[tokio::test]
    async fn growing_capacity_admits_waiters() {
        let s = sched(1, 0);
        let _a = s.acquire("m", Agent).await.unwrap();
        let w = pending(&s, Agent).await;
        assert!(!w.is_finished());
        s.set_capacity("m", 2);
        let _b = w.await.unwrap();
        assert!(s.stats()["m"].discovered);
        assert!(!s.wants_discovery("m"), "discovered models are not asked again");
    }

    #[tokio::test]
    async fn models_are_independent() {
        let s = sched(1, 0);
        let _a = s.acquire("m", Agent).await.unwrap();
        let _b = tokio::time::timeout(Duration::from_millis(100), s.acquire("other", Agent))
            .await
            .expect("another model's slots are separate")
            .unwrap();
    }

    #[tokio::test]
    async fn discovery_is_rate_limited() {
        let s = sched(2, 0);
        drop(s.acquire("m", Agent).await.unwrap());
        assert!(s.wants_discovery("m"));
        assert!(!s.wants_discovery("m"));
        assert!(!s.wants_discovery("unknown"));
    }
}
