use futures::{
    channel::oneshot,
    future::{AbortHandle, Abortable},
    task::AtomicWaker,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};
use wasm_bindgen::JsValue;

#[cfg(all(
    target_feature = "atomics",
    target_feature = "bulk-memory",
    target_feature = "mutable-globals"
))]
use crate::worker;

/// Runs `f` on a new Web Worker and returns a handle to its result.
///
/// `f` may block its worker, for example in [`sleep_blocking`](crate::time::sleep_blocking),
/// and the worker stops once `f` returns. `f` and its result cross threads, so
/// both must be [`Send`]:
///
/// ```compile_fail,E0277
/// let local = std::rc::Rc::new(1);
/// wasmt::task::spawn_blocking(move || *local);
/// ```
///
/// Available only with the `atomics` target feature, which workers need.
#[cfg(all(
    target_feature = "atomics",
    target_feature = "bulk-memory",
    target_feature = "mutable-globals"
))]
pub fn spawn_blocking<T>(f: impl FnOnce() -> T + Send + 'static) -> blocking::JoinHandle<T>
where
    T: Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    let state = Arc::new(TaskState::default());
    let task_state = state.clone();
    let worker_state = state.clone();
    worker::spawn_blocking(
        move || task_state.complete(tx, f()),
        move |panicked| worker_state.end(panicked),
    );
    blocking::JoinHandle { rx, state }
}

/// Runs `future` on a new Web Worker and returns a handle to its output.
///
/// The future moves to the worker, so it must be [`Send`], and so must its
/// output:
///
/// ```compile_fail,E0277
/// let local = std::rc::Rc::new(1);
/// wasmt::task::spawn(std::future::ready(local));
/// ```
///
/// A future that holds values bound to one thread is built on its worker with
/// [`spawn_pinned`] instead:
///
/// ```no_run
/// let handle = wasmt::task::spawn_pinned(|| {
///     let local = std::rc::Rc::new(1);
///     async move { *local }
/// });
/// ```
///
/// The worker stops once the future completes, as with [`spawn_pinned`].
pub fn spawn<F>(future: F) -> r#async::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    spawn_pinned(move || future)
}

/// Runs the future that `f` returns on a new Web Worker, and returns a handle
/// to its output.
///
/// `f` is called on the worker when the task starts, so the future it returns
/// is made there and stays there: it need not be [`Send`], and may hold values
/// bound to that thread. Only `f` and the output cross threads.
///
/// The worker shares this module and its memory. It stops once the future
/// completes, and the tasks the future started on it with [`spawn_local`] stop
/// with it, without being dropped.
///
/// Without the `atomics` target feature there are no workers: `f` is called on
/// the current thread when the task starts, and the future runs there, as with
/// [`spawn_local`].
pub fn spawn_pinned<F, Fut>(f: F) -> r#async::JoinHandle<Fut::Output>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future + 'static,
    Fut::Output: Send + 'static,
{
    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    {
        let (tx, rx) = oneshot::channel();
        let (abort_handle, abort_registration) = AbortHandle::new_pair();
        let state = Arc::new(TaskState::default());
        let task_state = state.clone();
        let worker_state = state.clone();
        worker::spawn(
            move || {
                let future = Abortable::new(f(), abort_registration);
                Box::pin(async move {
                    if let Ok(output) = future.await {
                        task_state.complete(tx, output);
                    }
                })
            },
            move |panicked| worker_state.end(panicked),
        );
        r#async::JoinHandle {
            abort_handle,
            aborted: false,
            rx,
            state,
        }
    }
    #[cfg(not(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    )))]
    {
        spawn_local(async move { f().await })
    }
}

/// Runs `future` on the current thread and returns a handle to its output.
///
/// The future runs on this thread's event loop, through `wasm_bindgen_futures`,
/// so it need not be [`Send`].
pub fn spawn_local<F>(future: F) -> r#async::JoinHandle<F::Output>
where
    F: Future + 'static,
    F::Output: 'static,
{
    let (tx, rx) = oneshot::channel();
    let (abort_handle, abort_registration) = AbortHandle::new_pair();
    let abortable_future = Abortable::new(future, abort_registration);
    let state = Arc::new(TaskState::default());
    let task_state = state.clone();
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(output) = abortable_future.await {
            task_state.complete(tx, output);
        }
    });
    r#async::JoinHandle {
        abort_handle,
        aborted: false,
        rx,
        state,
    }
}

/// What a task shares with its handle, beside the channel of its output.
#[derive(Default)]
pub(crate) struct TaskState {
    /// Set once the task has ended: once it has sent its output, or once its
    /// worker has stopped first.
    finished: AtomicBool,
    /// Set once the task's worker has stopped before the task completed.
    panicked: AtomicBool,
    /// The task's joiner, woken when `panicked` is set.
    joiner: AtomicWaker,
}

impl TaskState {
    /// Sends the task's output on `tx`, and marks the task finished.
    fn complete<T>(&self, tx: oneshot::Sender<T>, output: T) {
        tx.send(output).ok();
        self.finished.store(true, Ordering::Release);
    }

    /// Records how the task's worker ended: `panicked` if it stopped before the
    /// task completed, which ends the task and wakes its joiner.
    #[cfg_attr(
        not(all(
            target_feature = "atomics",
            target_feature = "bulk-memory",
            target_feature = "mutable-globals"
        )),
        allow(dead_code)
    )]
    pub(crate) fn end(&self, panicked: bool) {
        if panicked {
            self.panicked.store(true, Ordering::Release);
            self.finished.store(true, Ordering::Release);
            self.joiner.wake();
        }
    }

    /// Whether the task has ended.
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Polls for the task's output on `rx`: `None` once it can no longer come,
    /// the task having been dropped or its worker having stopped first.
    fn poll_output<T>(
        &self,
        rx: &mut oneshot::Receiver<T>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<T>> {
        if let Poll::Ready(output) = Pin::new(rx).poll(cx) {
            return Poll::Ready(output.ok());
        }
        self.joiner.register(cx.waker());
        if self.panicked.load(Ordering::Acquire) {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }
}

pub mod r#async {
    use super::*;

    pub struct JoinHandle<T> {
        pub(crate) abort_handle: AbortHandle,
        pub(crate) aborted: bool,
        pub(crate) rx: futures::channel::oneshot::Receiver<T>,
        pub(crate) state: Arc<TaskState>,
    }

    impl<T> JoinHandle<T> {
        /// Waits for the task's output.
        ///
        /// Ends with [`JoinError::Aborted`] once the task has been aborted
        /// through this handle, and with [`JoinError::Panic`] once it cannot
        /// complete. A panic on a worker stops that worker: the thread that
        /// spawned the task learns so from the worker's last message, which it
        /// handles in its event loop, so the join ends only once that thread
        /// gets to it.
        pub async fn join(mut self) -> Result<T, JoinError> {
            std::future::poll_fn(|cx| self.state.poll_output(&mut self.rx, cx))
                .await
                .ok_or(if self.aborted {
                    JoinError::Aborted
                } else {
                    JoinError::Panic
                })
        }

        pub fn abort(&mut self) {
            self.abort_handle.abort();
            self.aborted = true;
            self.rx.close();
        }

        /// Whether the task has ended, so that [`join`](Self::join) would not
        /// wait: it has completed, even if its output is still unread, it was
        /// aborted through this handle, or its worker stopped first.
        pub fn is_finished(&self) -> bool {
            self.aborted || self.state.is_finished()
        }
    }
}

pub mod blocking {
    use super::*;

    pub struct JoinHandle<T> {
        pub(crate) rx: futures::channel::oneshot::Receiver<T>,
        pub(crate) state: Arc<TaskState>,
    }

    impl<T> JoinHandle<T> {
        /// Waits for the task's result.
        ///
        /// Ends with [`JoinError::Panic`] once the task cannot complete, as
        /// [`r#async::JoinHandle::join`](super::r#async::JoinHandle::join)
        /// does.
        pub async fn join(mut self) -> Result<T, JoinError> {
            std::future::poll_fn(|cx| self.state.poll_output(&mut self.rx, cx))
                .await
                .ok_or(JoinError::Panic)
        }

        /// Whether the task has ended, so that [`join`](Self::join) would not
        /// wait: it has completed, even if its result is still unread, or its
        /// worker stopped first.
        pub fn is_finished(&self) -> bool {
            self.state.is_finished()
        }
    }
}

/// Why a task's join ends without its output.
#[derive(PartialEq)]
pub enum JoinError {
    /// The task was aborted through its handle.
    Aborted,
    /// The task cannot complete: it panicked, or its worker stopped first, as
    /// it does when another task on it panics or when it fails to start.
    Panic,
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JoinError::Aborted => write!(f, "thread was aborted"),
            JoinError::Panic => write!(f, "thread panicked"),
        }
    }
}

impl std::fmt::Debug for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JoinError::Aborted => write!(f, "JoinError::Aborted"),
            JoinError::Panic => write!(f, "JoinError::Panic"),
        }
    }
}

impl std::error::Error for JoinError {}

impl From<JoinError> for JsValue {
    fn from(err: JoinError) -> Self {
        match err {
            JoinError::Aborted => JsValue::from_str("thread was aborted"),
            JoinError::Panic => JsValue::from_str("thread panicked"),
        }
    }
}

impl From<JoinError> for std::io::Error {
    fn from(err: JoinError) -> Self {
        match err {
            JoinError::Aborted => std::io::Error::other("thread was aborted"),
            JoinError::Panic => std::io::Error::other("thread panicked"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::time;

    use super::*;

    use wasm_bindgen::prelude::wasm_bindgen;
    use wasm_bindgen_test::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(thread_local_v2, js_name = "performance")]
        pub static PERFORMANCE: web_sys::Performance;
    }

    wasm_bindgen_test_configure!(run_in_browser);

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_spawn_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn(async move {
            time::sleep_blocking(Duration::from_millis(100));
            1
        });
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[wasm_bindgen_test]
    async fn test_spawn_pinned_calls_f_on_the_task() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let called = Arc::new(AtomicBool::new(false));
        let handle = spawn_pinned({
            let called = called.clone();
            move || {
                called.store(true, Ordering::SeqCst);
                async { 1 }
            }
        });
        assert!(!called.load(Ordering::SeqCst));
        assert_eq!(handle.join().await.unwrap(), 1);
        assert!(called.load(Ordering::SeqCst));
    }

    #[wasm_bindgen_test]
    async fn test_spawn_pinned_builds_the_future_on_its_worker() {
        let handle = spawn_pinned(|| {
            let built_on_a_worker = crate::utils::is_worker_scope();
            // Bound to the thread that makes it, and held across an await.
            let local = std::rc::Rc::new(std::cell::Cell::new(1));
            async move {
                time::sleep(Duration::from_millis(10)).await;
                local.set(local.get() + 1);
                (built_on_a_worker, local.get())
            }
        });
        let workers = cfg!(all(
            target_feature = "atomics",
            target_feature = "bulk-memory",
            target_feature = "mutable-globals"
        ));
        assert_eq!(handle.join().await.unwrap(), (workers, 2));
    }

    #[wasm_bindgen_test]
    async fn test_completed_local_task_is_finished() {
        let (done_tx, done_rx) = oneshot::channel();
        let handle = spawn_local(async move {
            done_tx.send(()).ok();
            1
        });
        assert!(!handle.is_finished());
        done_rx.await.unwrap();
        // The task completed in the poll that sent `done`; its output waits
        // unread.
        assert!(handle.is_finished());
        assert_eq!(handle.join().await, Ok(1));
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_completed_tasks_on_workers_are_finished() {
        let task = spawn(async { 1 });
        let blocking = spawn_blocking(|| 1);
        // Their outputs wait unread.
        let finished = holds_within_a_second(|| task.is_finished() && blocking.is_finished());
        assert!(finished.await);
        assert_eq!(task.join().await, Ok(1));
        assert_eq!(blocking.join().await, Ok(1));
    }

    /// Whether `condition` holds within a second, checked again after each
    /// millisecond.
    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    async fn holds_within_a_second(condition: impl Fn() -> bool) -> bool {
        let start = PERFORMANCE.with(|performance| performance.now());
        while !condition() {
            if PERFORMANCE.with(|performance| performance.now()) - start > 1000.0 {
                return false;
            }
            time::sleep(Duration::from_millis(1)).await;
        }
        true
    }

    /// Panics, which under `panic = "abort"` traps the thread it runs on.
    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    fn panicking() -> u32 {
        panic!("this task panics")
    }

    /// The output of `join`, or `None` if it has not ended within a second,
    /// and the milliseconds it took.
    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    async fn within_a_second<T>(
        join: impl Future<Output = Result<T, JoinError>>,
    ) -> (Option<Result<T, JoinError>>, f64) {
        use futures::future::{Either, select};

        let start = PERFORMANCE.with(|performance| performance.now());
        let output = match select(
            std::pin::pin!(join),
            std::pin::pin!(time::sleep(Duration::from_secs(1))),
        )
        .await
        {
            Either::Left((output, _)) => Some(output),
            Either::Right(_) => None,
        };
        let took = PERFORMANCE.with(|performance| performance.now()) - start;
        web_sys::console::log_1(&format!("the join ended after {took:.1} ms").into());
        (output, took)
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_panic_ends_the_join() {
        let handle = spawn(async { panicking() });
        let (output, _) = within_a_second(handle.join()).await;
        assert_eq!(output, Some(Err(JoinError::Panic)));
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_panic_after_an_await_ends_the_join() {
        let handle = spawn_pinned(|| async {
            time::sleep(Duration::from_millis(10)).await;
            panicking()
        });
        let (output, _) = within_a_second(handle.join()).await;
        assert_eq!(output, Some(Err(JoinError::Panic)));
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_panic_building_a_pinned_task_ends_the_join() {
        let handle = spawn_pinned(|| std::future::ready(panicking()));
        let (output, _) = within_a_second(handle.join()).await;
        assert_eq!(output, Some(Err(JoinError::Panic)));
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_panic_beside_the_task_ends_the_join() {
        // A task on the same worker panics: the worker stops, and the task with it.
        let handle = spawn(async {
            spawn_local(async { panicking() });
            std::future::pending::<u32>().await
        });
        let (output, _) = within_a_second(handle.join()).await;
        assert_eq!(output, Some(Err(JoinError::Panic)));
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_panic_in_a_blocking_task_ends_the_join() {
        let handle = spawn_blocking(panicking);
        let (output, _) = within_a_second(handle.join()).await;
        assert_eq!(output, Some(Err(JoinError::Panic)));
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_panic_in_a_task_in_a_task_ends_only_its_join() {
        // The inner worker stops; the outer one, which spawned it, goes on.
        let handle = spawn_pinned(|| async {
            let inner = spawn(async { panicking() });
            let inner = inner.join().await;
            time::sleep(Duration::from_millis(50)).await;
            inner
        });
        let (output, _) = within_a_second(handle.join()).await;
        assert_eq!(output, Some(Ok(Err(JoinError::Panic))));
    }

    #[wasm_bindgen_test]
    async fn test_spawn_local_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn_local(async move {
            time::sleep(Duration::from_millis(100)).await;
            1
        });
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_spawn_blocking_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn_blocking(|| {
            time::sleep_blocking(Duration::from_millis(100));
            1
        });
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_task_in_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn(async move {
            let handle = spawn(async move {
                time::sleep_blocking(Duration::from_millis(100));
                1
            });
            handle.join().await.unwrap()
        });
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_local_task_in_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn(async move {
            let handle = spawn_local(async move {
                time::sleep(Duration::from_millis(100)).await;
                1
            });
            handle.join().await.unwrap()
        });
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_blocking_task_in_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn(async move {
            let handle = spawn_blocking(|| {
                time::sleep_blocking(Duration::from_millis(100));
                1
            });
            handle.join().await.unwrap()
        });
        assert_eq!(handle.join().await, Ok(1));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_task_in_local_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn_local(async move {
            let handle = spawn(async move {
                time::sleep_blocking(Duration::from_millis(100));
                1
            });
            handle.join().await.unwrap()
        });
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[wasm_bindgen_test]
    async fn test_local_task_in_local_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn_local(async move {
            let handle = spawn_local(async move {
                time::sleep(Duration::from_millis(100)).await;
                1
            });
            handle.join().await.unwrap()
        });
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_blocking_task_in_local_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn_local(async move {
            let handle = spawn_blocking(|| {
                time::sleep_blocking(Duration::from_millis(100));
                1
            });
            handle.join().await.unwrap()
        });
        assert_eq!(handle.join().await, Ok(1));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_abort_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let mut handle = spawn(async move {
            time::sleep_blocking(Duration::from_millis(1000));
            1
        });
        assert!(!handle.is_finished());
        handle.abort();
        assert!(handle.is_finished());
        assert!(handle.aborted);
        assert!(handle.join().await == Err(JoinError::Aborted));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 1000.0);
    }

    #[wasm_bindgen_test]
    async fn test_abort_local_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let mut handle = spawn_local(async move {
            time::sleep(Duration::from_millis(100)).await;
            1
        });
        assert!(!handle.is_finished());
        handle.abort();
        assert!(handle.is_finished());
        assert!(handle.aborted);
        assert!(handle.join().await == Err(JoinError::Aborted));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 100.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_abort_task_in_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn(async move {
            let mut handle = spawn(async move {
                time::sleep_blocking(Duration::from_millis(1000));
                1
            });
            assert!(!handle.is_finished());
            handle.abort();
            assert!(handle.is_finished());
            assert!(handle.aborted);
            assert!(handle.join().await == Err(JoinError::Aborted));
            1
        });
        assert!(!handle.is_finished());
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 1000.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_abort_task_in_local_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let mut handle = spawn_local(async move {
            let handle = spawn(async move {
                time::sleep_blocking(Duration::from_millis(1000));
                1
            });
            handle.join().await.unwrap()
        });
        assert!(!handle.is_finished());
        handle.abort();
        assert!(handle.is_finished());
        assert!(handle.aborted);
        assert!(handle.join().await == Err(JoinError::Aborted));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 1000.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_abort_task_in_blocking_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn_blocking(|| {
            futures::executor::block_on(async move {
                let mut handle = spawn(async move {
                    time::sleep_blocking(Duration::from_millis(1000));
                    1
                });
                assert!(!handle.is_finished());
                handle.abort();
                assert!(handle.is_finished());
                assert!(handle.aborted);
                assert!(handle.join().await == Err(JoinError::Aborted));
                1
            })
        });
        assert_eq!(handle.join().await, Ok(1));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 1000.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_abort_local_task_in_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn(async move {
            let mut handle = spawn_local(async move {
                time::sleep(Duration::from_millis(1000)).await;
                1
            });
            assert!(!handle.is_finished());
            handle.abort();
            assert!(handle.is_finished());
            assert!(handle.aborted);
            assert!(handle.join().await == Err(JoinError::Aborted));
            1
        });
        assert!(!handle.is_finished());
        assert_eq!(handle.join().await.unwrap(), 1);
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 1000.0);
    }

    #[wasm_bindgen_test]
    async fn test_abort_local_task_in_local_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let mut handle = spawn_local(async move {
            let handle = spawn_local(async move {
                time::sleep(Duration::from_millis(1000)).await;
                1
            });
            handle.join().await.unwrap()
        });
        assert!(!handle.is_finished());
        handle.abort();
        assert!(handle.is_finished());
        assert!(handle.aborted);
        assert!(handle.join().await == Err(JoinError::Aborted));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 1000.0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_abort_local_task_in_blocking_task() {
        let start = PERFORMANCE.with(|performance| performance.now());
        let handle = spawn_blocking(|| {
            futures::executor::block_on(async move {
                let mut handle = spawn_local(async move {
                    time::sleep(Duration::from_millis(1000)).await;
                    1
                });
                assert!(!handle.is_finished());
                handle.abort();
                assert!(handle.is_finished());
                assert!(handle.aborted);
                assert!(handle.join().await == Err(JoinError::Aborted));
                1
            })
        });
        assert_eq!(handle.join().await, Ok(1));
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start < 1000.0);
    }
}
