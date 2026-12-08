// Browser-safe host imports for soli_playground_bg.wasm.
//
// Plain synchronous ES exports (no WebAssembly.Suspending / JSPI required), so
// the Playground runs across Chrome, Firefox, Safari, and Edge inside a
// capability-stripped Web Worker. All external I/O bindings (D1, SQL, R2,
// Email, Queues) are unconditionally denied.

let memoryRef = null;
let logSink = null;

export function setPlaygroundHost(wasmExports, onLog) {
  memoryRef = wasmExports?.memory ?? null;
  logSink = onLog ?? null;
}

export function soli_log(level, ptr, len) {
  if (!memoryRef) return;
  const bytes = new Uint8Array(memoryRef.buffer, ptr, len);
  const text = new TextDecoder().decode(bytes).replace(/\x1b\[[0-9;]*m/g, "");
  if (logSink) {
    logSink(level, text);
  }
}

export function soli_yield() {
  throw new Error("SecurityError: async network/database suspension is disabled in the Playground sandbox");
}

function deniedBinding() {
  throw new Error("SecurityError: external database, storage, mail, and queue bindings are disabled in the Playground sandbox");
}

export function soli_d1() { return deniedBinding(); }
export function soli_d1_batch() { return deniedBinding(); }
export function soli_sql() { return deniedBinding(); }
export function soli_r2() { return deniedBinding(); }
export function soli_email() { return deniedBinding(); }
export function soli_queue_send() { return deniedBinding(); }
