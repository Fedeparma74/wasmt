import MyWorker from './worker?worker';

/**
 * Creates the worker and sends the initial data.
 * Called from Rust.
 * @param {WebAssembly.Module} module - The compiled WASM module.
 * @param {WebAssembly.Memory} memory - The WASM memory (often SharedArrayBuffer).
 * @param {number} ptr - A pointer for the worker entry point.
 * @param {boolean} isAsync - Whether the function to run in the worker is async.
 * @param {function(boolean): void} onEnd - Called once the worker has ended:
 *   with `true` if it stopped before its work completed.
 * @returns {Worker} The created Worker instance.
 */
export function spawnWorkerAndSendData(module, memory, ptr, isAsync, onEnd) {
  const worker = new MyWorker();
  let ended = false;
  const end = panicked => {
    if (!ended) {
      ended = true;
      if (panicked) {
        worker.terminate();
      }
      onEnd(panicked);
    }
  };
  worker.addEventListener('message', event => {
    const how = event.data && event.data.wasmtEnd;
    if (how === 'exit') {
      end(false);
    } else if (how === 'panic') {
      end(true);
    }
  });
  // A worker whose script fails to load never runs, so it cannot tell how it
  // ended: its parent gets a plain `error` event, not an `ErrorEvent`.
  worker.addEventListener('error', event => {
    if (!(event instanceof ErrorEvent)) {
      end(true);
    }
  });
  worker.postMessage([module, memory, ptr, isAsync]);
  return worker;
}
