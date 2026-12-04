//! Sleeps dropped before they end leave nothing behind.

use std::{
    future::Future as _,
    pin::pin,
    task::{Context, Waker},
    time::Duration,
};

use js_sys::{Function, Reflect, WebAssembly};
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_test::*;

wasm_bindgen_test_configure!(run_in_browser);

/// How many sleeps the test drops.
const SLEEPS: usize = 100_000;

/// How many sleeps are dropped before the first measure, so that it sees the
/// memory a sleep needs while it runs.
const WARM_UP: usize = SLEEPS / 100;

/// How much the memory may grow, as a share of the first measure.
const GROWTH: f64 = 0.05;

/// Starts `count` sleeps far longer than the test, each dropped after its first
/// poll.
fn drop_sleeps(count: usize) {
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..count {
        let mut sleep = pin!(wasmt::time::sleep(Duration::from_secs(3600)));
        assert!(sleep.as_mut().poll(&mut cx).is_pending());
    }
}

/// The bytes of the module's memory, and those of the JavaScript heap when the
/// browser can collect its garbage on demand and report the heap's size, as
/// Chrome does with the flags in `webdriver.json`.
fn measure() -> (f64, Option<f64>) {
    let global = js_sys::global();
    let get = |target: &JsValue, key: &str| Reflect::get(target, &key.into()).ok();
    let gc = get(&global, "gc").and_then(|gc| gc.dyn_into::<Function>().ok());
    let heap = gc.and_then(|gc| {
        gc.call0(&JsValue::UNDEFINED).ok()?;
        let memory = get(&get(&global, "performance")?, "memory")?;
        get(&memory, "usedJSHeapSize")?.as_f64()
    });
    let buffer = wasm_bindgen::memory()
        .unchecked_into::<WebAssembly::Memory>()
        .buffer();
    let wasm = get(&buffer, "byteLength").and_then(|length| length.as_f64());
    (wasm.expect("the memory has a length"), heap)
}

#[wasm_bindgen_test]
fn test_dropped_sleeps_leave_memory_flat() {
    drop_sleeps(WARM_UP);
    let (wasm_before, heap_before) = measure();
    drop_sleeps(SLEEPS);
    let (wasm_after, heap_after) = measure();

    let growth = |before: f64, after: f64| after / before - 1.0;
    web_sys::console::log_1(
        &format!(
            "{SLEEPS} sleeps dropped: wasm memory {wasm_before} -> {wasm_after} bytes ({:+.2}%), \
             JS heap {heap_before:?} -> {heap_after:?} bytes",
            growth(wasm_before, wasm_after) * 100.0,
        )
        .into(),
    );
    assert!(growth(wasm_before, wasm_after) <= GROWTH);
    if let (Some(before), Some(after)) = (heap_before, heap_after) {
        web_sys::console::log_1(
            &format!("JS heap growth: {:+.2}%", growth(before, after) * 100.0).into(),
        );
        assert!(growth(before, after) <= GROWTH);
    }
}
