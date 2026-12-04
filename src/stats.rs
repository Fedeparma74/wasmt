//! Counts of the workers this crate spawns, for diagnostics.
//!
//! [`workers`] reads them, on any thread. Times are in milliseconds since the
//! Unix epoch, as `performance.timeOrigin + performance.now()` gives them on
//! the thread that takes them.
//!
//! Without the `atomics` target feature there are no workers, and the counts
//! stay at zero.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// The workers spawned so far, as [`workers`] reads them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workers {
    /// The workers spawned so far.
    pub spawned: u64,
    /// The workers that have ended so far, those in `panicked` included.
    pub exited: u64,
    /// The workers that stopped before their task completed: a task on them
    /// panicked, or they failed to start.
    pub panicked: u64,
    /// How long workers took to start their task once spawned.
    pub spawn_latency: SpawnLatency,
    /// The workers that have not ended, in the order they were spawned:
    /// `spawned - exited` of them. A worker ends for this count once the
    /// thread that spawned it learns so, in its event loop.
    pub alive: Vec<Worker>,
}

/// How long workers took from their spawn to the start of their task.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpawnLatency {
    /// The workers that have started their task.
    pub count: u64,
    /// The latency of the worker that started last.
    pub last: Duration,
    /// The longest latency.
    pub max: Duration,
    /// The sum of the latencies: `total / count` is their mean.
    pub total: Duration,
}

/// A worker that has not ended, as [`workers`] reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Worker {
    /// The worker's number: workers are numbered from 1 in the order they
    /// were spawned.
    pub id: u64,
    /// Whether the worker runs a blocking task, from
    /// [`spawn_blocking`](crate::task::spawn_blocking), rather than a future.
    pub blocking: bool,
    /// When the worker was spawned.
    pub spawned_at: f64,
    /// When the worker started its task, once it has.
    pub started_at: Option<f64>,
    /// When the worker last ran its heartbeat, once it has; see
    /// [`set_heartbeat`].
    pub last_heartbeat: Option<f64>,
}

/// Reads the counts of the workers spawned so far.
pub fn workers() -> Workers {
    let registry = registry();
    Workers {
        spawned: registry.spawned,
        exited: registry.exited,
        panicked: registry.panicked,
        spawn_latency: registry.spawn_latency,
        alive: registry.alive.iter().map(|record| record.read()).collect(),
    }
}

/// Sets how often the workers spawned from now on run a heartbeat, which
/// records the time in their [`Worker::last_heartbeat`]. `None`, the default,
/// spawns workers without one.
///
/// A worker runs its heartbeat on its event loop, beside its task, so a
/// heartbeat that falls behind shows a worker whose thread is busy or blocked.
/// A blocking task holds its worker's thread from the start, so its worker
/// runs none.
pub fn set_heartbeat(every: Option<Duration>) {
    registry().heartbeat = every;
}

/// What [`workers`] reads, and the heartbeat that new workers get.
struct Registry {
    spawned: u64,
    exited: u64,
    panicked: u64,
    spawn_latency: SpawnLatency,
    /// The records of the workers that have not ended, in the order they were
    /// spawned.
    alive: Vec<Arc<Record>>,
    /// How often the workers spawned from now on run a heartbeat.
    #[cfg_attr(
        not(all(
            target_feature = "atomics",
            target_feature = "bulk-memory",
            target_feature = "mutable-globals"
        )),
        allow(dead_code)
    )]
    heartbeat: Option<Duration>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    spawned: 0,
    exited: 0,
    panicked: 0,
    spawn_latency: SpawnLatency {
        count: 0,
        last: Duration::ZERO,
        max: Duration::ZERO,
        total: Duration::ZERO,
    },
    alive: Vec::new(),
    heartbeat: None,
});

/// Locks the registry. A page's main thread cannot block, so this spins
/// rather than waits; the lock is held for a few steps at a time.
fn registry() -> MutexGuard<'static, Registry> {
    loop {
        match REGISTRY.try_lock() {
            Ok(registry) => return registry,
            Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
        }
    }
}

/// The record of a worker, shared by the worker, the thread that spawned it,
/// and the registry while the worker has not ended. Only workers make records.
#[cfg_attr(
    not(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    )),
    allow(dead_code)
)]
pub(crate) struct Record {
    id: u64,
    blocking: bool,
    spawned_at: f64,
    /// How often the worker runs its heartbeat, if it does.
    heartbeat: Option<Duration>,
    /// The bits of the time the worker started its task, zero until it has.
    started_at: AtomicU64,
    /// The bits of the time the worker last ran its heartbeat, zero until it
    /// has.
    last_heartbeat: AtomicU64,
}

impl Record {
    /// What [`workers`] reads of this worker.
    fn read(&self) -> Worker {
        let time = |bits: &AtomicU64| match bits.load(Ordering::Acquire) {
            0 => None,
            bits => Some(f64::from_bits(bits)),
        };
        Worker {
            id: self.id,
            blocking: self.blocking,
            spawned_at: self.spawned_at,
            started_at: time(&self.started_at),
            last_heartbeat: time(&self.last_heartbeat),
        }
    }
}

#[cfg(all(
    target_feature = "atomics",
    target_feature = "bulk-memory",
    target_feature = "mutable-globals"
))]
mod recording {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        time::Duration,
    };

    use wasm_bindgen::prelude::wasm_bindgen;

    use super::{Record, registry};

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(thread_local_v2, js_name = "performance")]
        static PERFORMANCE: web_sys::Performance;
    }

    /// Milliseconds since the Unix epoch, on this thread's clock.
    fn now() -> f64 {
        PERFORMANCE.with(|performance| performance.time_origin() + performance.now())
    }

    impl Record {
        /// Registers a worker about to be spawned: a blocking one if
        /// `blocking`.
        pub(crate) fn spawn(blocking: bool) -> Arc<Record> {
            let spawned_at = now();
            let mut registry = registry();
            registry.spawned += 1;
            let record = Arc::new(Record {
                id: registry.spawned,
                blocking,
                spawned_at,
                heartbeat: registry.heartbeat.filter(|_| !blocking),
                started_at: AtomicU64::new(0),
                last_heartbeat: AtomicU64::new(0),
            });
            registry.alive.push(record.clone());
            record
        }

        /// Records, on the worker, that it starts its task.
        pub(crate) fn start(&self) {
            let started_at = now();
            self.started_at
                .store(started_at.to_bits(), Ordering::Release);
            let latency = Duration::try_from_secs_f64((started_at - self.spawned_at) / 1000.0)
                .unwrap_or_default();
            let spawn_latency = &mut registry().spawn_latency;
            spawn_latency.count += 1;
            spawn_latency.last = latency;
            spawn_latency.max = spawn_latency.max.max(latency);
            spawn_latency.total = spawn_latency.total.saturating_add(latency);
        }

        /// How often the worker runs its heartbeat, if it does.
        pub(crate) fn heartbeat(&self) -> Option<Duration> {
            self.heartbeat
        }

        /// Runs the worker's heartbeat every `every`, until dropped.
        pub(crate) async fn beat(&self, every: Duration) {
            loop {
                self.last_heartbeat
                    .store(now().to_bits(), Ordering::Release);
                crate::time::sleep(every).await;
            }
        }

        /// Records, on the thread that spawned the worker, that it has ended:
        /// `panicked` if it stopped before its task completed.
        pub(crate) fn end(&self, panicked: bool) {
            let mut registry = registry();
            if let Some(index) = registry
                .alive
                .iter()
                .position(|record| record.id == self.id)
            {
                registry.alive.remove(index);
                registry.exited += 1;
                registry.panicked += u64::from(panicked);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use wasm_bindgen_test::*;

    wasm_bindgen_test_configure!(run_in_browser);

    /// The worker numbered `id`, if it has not ended.
    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    fn alive(id: u64) -> Option<Worker> {
        workers().alive.into_iter().find(|worker| worker.id == id)
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_counts_a_worker_from_spawn_to_exit() {
        let before = workers();
        let task = crate::task::spawn(async { 1 });
        let spawned = workers();
        assert_eq!(spawned.spawned, before.spawned + 1);
        let worker = spawned.alive.last().cloned().expect("the worker is alive");
        assert_eq!(worker.id, spawned.spawned);
        assert!(!worker.blocking);
        assert!(worker.spawned_at > 0.0);

        assert_eq!(task.join().await, Ok(1));
        // The worker started its task before the task sent its output.
        let joined = workers();
        web_sys::console::log_1(&format!("{:?}", joined.spawn_latency).into());
        assert!(joined.spawn_latency.count > before.spawn_latency.count);
        assert!(joined.spawn_latency.last <= joined.spawn_latency.max);
        assert!(joined.spawn_latency.max <= joined.spawn_latency.total);

        // This thread learns from the worker's last message that it exited.
        let exited = crate::tests::holds_within_a_second(|| alive(worker.id).is_none());
        assert!(exited.await);
        let ended = workers();
        assert!(ended.exited > before.exited);
        assert_eq!(ended.panicked, before.panicked);
        assert_eq!(ended.alive.len() as u64, ended.spawned - ended.exited);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_counts_a_worker_that_panicked() {
        fn panicking() -> u32 {
            panic!("this task panics")
        }

        let before = workers();
        let task = crate::task::spawn(async { panicking() });
        let id = workers().spawned;
        assert_eq!(task.join().await, Err(crate::task::JoinError::Panic));
        // The worker's end is counted before its join ends.
        let after = workers();
        assert_eq!(after.panicked, before.panicked + 1);
        assert!(after.exited > before.exited);
        assert_eq!(alive(id), None);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_heartbeat_runs_on_workers_that_run_a_future() {
        use futures::channel::oneshot;

        set_heartbeat(Some(Duration::from_millis(1)));
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let task = crate::task::spawn(async move { stop_rx.await.ok() });
        let task_id = workers().spawned;
        let (unblock_tx, unblock_rx) = oneshot::channel::<()>();
        let blocking =
            crate::task::spawn_blocking(move || futures::executor::block_on(unblock_rx).ok());
        let blocking_id = workers().spawned;
        set_heartbeat(None);

        // Two heartbeats, one after the other.
        let beat = || alive(task_id).and_then(|worker| worker.last_heartbeat);
        assert!(crate::tests::holds_within_a_second(|| beat().is_some()).await);
        let first = beat().unwrap();
        let next = crate::tests::holds_within_a_second(|| beat().is_some_and(|beat| beat > first));
        assert!(next.await);

        // The blocking worker has started, and runs none.
        let started = crate::tests::holds_within_a_second(|| {
            alive(blocking_id).is_some_and(|worker| worker.started_at.is_some())
        });
        assert!(started.await);
        assert_eq!(alive(blocking_id).unwrap().last_heartbeat, None);

        stop_tx.send(()).unwrap();
        unblock_tx.send(()).unwrap();
        assert_eq!(task.join().await, Ok(Some(())));
        assert_eq!(blocking.join().await, Ok(Some(())));
    }

    #[cfg(not(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    )))]
    #[wasm_bindgen_test]
    async fn test_no_workers_without_the_atomics_feature() {
        assert_eq!(crate::task::spawn(async { 1 }).join().await, Ok(1));
        assert_eq!(workers(), Workers::default());
    }
}
