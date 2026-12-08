// Dedicated sandboxed Web Worker for the Soli Wasm Playground.
//
// Defense-in-depth inside the browser Worker:
// 1. All network & storage APIs (fetch, XHR, WebSocket, EventSource, IndexedDB,
//    CacheStorage, BroadcastChannel) are stripped immediately at Worker boot,
//    before any user code can execute.
// 2. The main thread compiles `soli_playground_bg.wasm` once into a
//    `WebAssembly.Module` and transfers it here, so infinite-loop termination
//    (`worker.terminate()`) respawns a fresh Worker in <10 ms with zero network.
// 3. Inside Wasm, Soli's filesystem, command execution, network, DB, and env
//    builtins are also replaced by deterministic `SecurityError` stubs.

import init, {
  playground_run,
  playground_format,
  playground_check,
  playground_version,
  __soli_reset,
} from "../wasm/soli_playground.js";
import { setPlaygroundHost } from "../wasm/jspi.js";

// Strip network, storage, and cross-context channels inside this Worker scope.
(function lockDownWorkerGlobals() {
  const deny = (api) => () => {
    throw new Error(`SecurityError: ${api} is disabled inside the Playground Web Worker`);
  };
  const blockedGlobals = [
    "fetch",
    "XMLHttpRequest",
    "WebSocket",
    "EventSource",
    "WebTransport",
    "BroadcastChannel",
    "SharedWorker",
    "Worker",
    "importScripts",
    "indexedDB",
    "caches",
  ];
  for (const name of blockedGlobals) {
    try {
      Object.defineProperty(self, name, {
        value: name === "fetch" ? (..._args) => Promise.reject(new Error("SecurityError: fetch disabled in Playground Worker")) : deny(name),
        writable: false,
        configurable: false,
      });
    } catch (_e) {
      try { self[name] = undefined; } catch (_e2) {}
    }
  }
  if (self.navigator && "sendBeacon" in self.navigator) {
    try {
      Object.defineProperty(self.navigator, "sendBeacon", {
        value: deny("navigator.sendBeacon"),
        writable: false,
        configurable: false,
      });
    } catch (_e) {}
  }
})();

let compiledModule = null;
let wasmExports = null;
let logBuffer = [];

function bootFromModule(mod) {
  wasmExports = null;
  return init({ module_or_path: mod }).then((exports) => {
    wasmExports = exports;
    setPlaygroundHost(exports, (level, text) => {
      logBuffer.push({ level, text });
    });
    return exports;
  });
}

self.onmessage = async (event) => {
  const msg = event.data || {};

  if (msg.cmd === "init") {
    try {
      compiledModule = msg.module;
      await bootFromModule(compiledModule);
      self.postMessage({
        id: msg.id,
        type: "ready",
        version: playground_version(),
      });
    } catch (err) {
      self.postMessage({
        id: msg.id,
        type: "init_error",
        error: String(err?.message || err),
      });
    }
    return;
  }

  if (!wasmExports && compiledModule) {
    try {
      await bootFromModule(compiledModule);
    } catch (err) {
      self.postMessage({
        id: msg.id,
        type: "error",
        error: "Failed to re-initialize Wasm sandbox: " + String(err?.message || err),
      });
      return;
    }
  }

  if (!wasmExports) {
    self.postMessage({
      id: msg.id,
      type: "error",
      error: "Wasm runtime is not initialized yet.",
    });
    return;
  }

  logBuffer = [];
  try {
    if (msg.cmd === "run") {
      const raw = playground_run(
        String(msg.source || ""),
        String(msg.template || ""),
        Boolean(msg.enforceTypes),
      );
      const parsed = JSON.parse(raw);
      parsed.logs = logBuffer;
      self.postMessage({ id: msg.id, type: "run_result", result: parsed });
    } else if (msg.cmd === "format") {
      const raw = playground_format(String(msg.source || ""));
      self.postMessage({ id: msg.id, type: "format_result", result: JSON.parse(raw) });
    } else if (msg.cmd === "check") {
      const raw = playground_check(String(msg.source || ""));
      self.postMessage({ id: msg.id, type: "check_result", result: JSON.parse(raw) });
    }
  } catch (err) {
    // Recover from any Rust panic / Wasm trap (`panic = "abort"`) by resetting
    // and rebooting clean linear memory on the next request.
    if (err instanceof WebAssembly.RuntimeError) {
      try { __soli_reset(); } catch (_e) {}
      wasmExports = null;
    }
    self.postMessage({
      id: msg.id,
      type: "error",
      error: String(err?.message || err),
    });
  }
};
