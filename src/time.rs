use std::{
    cell::Cell,
    future::Future,
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
    time::Duration,
};

use wasm_bindgen::{JsCast as _, closure::Closure, prelude::wasm_bindgen};

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = "setTimeout")]
    fn set_timeout(handler: &js_sys::Function, timeout: i32) -> i32;

    #[wasm_bindgen(js_name = "clearTimeout")]
    fn clear_timeout(id: i32);
}

/// Waits until `dur` has passed, on the current thread's event loop.
///
/// The wait is a `setTimeout` timer on this thread, cleared if the future is
/// dropped first. It lasts at least `dur`, rounded up to whole milliseconds; a
/// wait beyond `i32::MAX` milliseconds, the most one timer takes, runs as
/// several timers in a row.
pub async fn sleep(dur: Duration) {
    Timer::start(dur).await
}

/// A wait on this thread's event loop, made of `setTimeout` timers set one
/// after the other.
struct Timer {
    /// What the timer's callback shares with the timer.
    shared: Rc<Shared>,
    /// Called by `setTimeout` when the current timer fires.
    callback: Closure<dyn FnMut()>,
    /// The id of the current timer.
    id: i32,
    /// The milliseconds of the wait left after the current timer.
    remaining: u128,
}

/// What a [`Timer`] shares with its callback.
#[derive(Default)]
struct Shared {
    /// Set when the current timer fires.
    fired: Cell<bool>,
    /// The task waiting on the timer.
    waker: Cell<Option<Waker>>,
}

impl Timer {
    /// Starts a wait of `dur`, rounded up to whole milliseconds.
    fn start(dur: Duration) -> Self {
        let shared = Rc::new(Shared::default());
        let callback = Closure::new({
            let shared = shared.clone();
            move || {
                shared.fired.set(true);
                if let Some(waker) = shared.waker.take() {
                    waker.wake();
                }
            }
        });
        let mut timer = Timer {
            shared,
            callback,
            id: 0,
            remaining: dur.as_nanos().div_ceil(1_000_000),
        };
        timer.set_next();
        timer
    }

    /// Sets the next timer, for as much of the remaining wait as one timer
    /// takes.
    fn set_next(&mut self) {
        let ms = self.remaining.min(i32::MAX as u128);
        self.remaining -= ms;
        self.id = set_timeout(self.callback.as_ref().unchecked_ref(), ms as i32);
    }
}

impl Future for Timer {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.shared.fired.take() {
            if self.remaining == 0 {
                return Poll::Ready(());
            }
            self.set_next();
        }
        self.shared.waker.set(Some(cx.waker().clone()));
        Poll::Pending
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // A cleared timer never calls `callback`, which then drops with its
        // JavaScript function.
        clear_timeout(self.id);
    }
}

/// Blocks the current thread until `dur` has passed.
///
/// Use it on workers only, as in [`spawn_blocking`](crate::task::spawn_blocking):
/// a page's main thread cannot block, so there this traps, and without the
/// `atomics` target feature it panics.
pub fn sleep_blocking(dur: Duration) {
    std::thread::sleep(dur);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    use wasm_bindgen_test::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(thread_local_v2, js_name = "performance")]
        pub static PERFORMANCE: web_sys::Performance;
    }

    wasm_bindgen_test_configure!(run_in_browser);

    #[wasm_bindgen_test]
    async fn test_sleep() {
        let start = PERFORMANCE.with(|performance| performance.now());
        sleep(Duration::from_millis(100)).await;
        let end = PERFORMANCE.with(|performance| performance.now());
        assert!(end - start >= 100.0);
    }

    #[wasm_bindgen_test]
    async fn test_dropped_sleep_never_wakes() {
        use std::{
            future::Future as _,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            task::{Context, Wake, Waker},
        };

        /// Counts the wakes of the task it wakes.
        struct Wakes(AtomicUsize);

        impl Wake for Wakes {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let wakes = Arc::new(Wakes(AtomicUsize::new(0)));
        let waker = Waker::from(wakes.clone());
        let wait = Duration::from_millis(1);
        {
            let mut dropped = std::pin::pin!(sleep(wait));
            assert!(
                dropped
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
        }
        // Timers with equal waits run in the order they were set, so this one
        // ends after the dropped one would have.
        sleep(wait).await;
        assert_eq!(wakes.0.load(Ordering::SeqCst), 0);
    }

    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    #[wasm_bindgen_test]
    async fn test_sleep_blocking() {
        let handle = crate::task::spawn(async move {
            let start = PERFORMANCE.with(|performance| performance.now());
            sleep_blocking(Duration::from_millis(100));
            let end = PERFORMANCE.with(|performance| performance.now());
            end - start
        });
        assert!(handle.join().await.unwrap() >= 100.0);
    }
}
