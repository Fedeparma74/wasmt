import init, * as wasmPkg from '__WASMT_WASM_PKG__';

// This module is also imported where workers are spawned, for the class below:
// only a worker sets up the handlers.
if (typeof WorkerGlobalScope !== 'undefined' && self instanceof WorkerGlobalScope) {
    // Tells the parent, once, how this worker ended: 'exit' once its work has
    // completed, 'panic' when it stopped first.
    let ended = false;
    const end = how => {
        if (!ended) {
            ended = true;
            self.postMessage({ wasmtEnd: how });
        }
    };

    // A trap, which a Rust panic is under `panic = "abort"`, leaves the tasks
    // on this worker part-way through, so the worker stops.
    const stopOnTrap = error => {
        if (error instanceof WebAssembly.RuntimeError) {
            end('panic');
            close();
        }
    };
    self.addEventListener('error', event => stopOnTrap(event.error));
    self.addEventListener('unhandledrejection', event => stopOnTrap(event.reason));

    self.onmessage = async event => {
        const [module, memory, ptr, isAsync] = event.data;

        let initialised;
        try {
            initialised = await init({ module_or_path: module, memory });
        } catch (err) {
            console.error('[Worker] Error:', err);
            end('panic');
            close();
            return;
        }

        if (isAsync) {
            await wasmPkg.async_worker_entry_point(ptr);
        } else {
            wasmPkg.worker_entry_point(ptr);
        }

        initialised.__wbindgen_thread_destroy();
        end('exit');
        close();
    };

    self.onerror = err => {
        console.error('[Worker] Error:', err);
    };
}

export function includeWorker() { }

export default class MyWorker {
    constructor() {
        return new Worker(new URL('./worker.js', import.meta.url), {
            type: 'module',
            name: 'MyWorker'
        });
    }
}
