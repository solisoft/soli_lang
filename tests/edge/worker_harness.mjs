// Loads edge/js/worker.js as it is written, under Node: its imports replaced by
// stubs, and the wasm module by a JS one whose answers a test writes.
import { readFileSync } from "node:fs";

const source = readFileSync(new URL("../../edge/js/worker.js", import.meta.url), "utf8");

// `answer(entry, input)`: what the wasm export `entry` returns for `input` (its
// JSON; a request's head). It may be async, and may throw a trap.
export async function loadWorker(answer) {
  const state = { boots: 0, inside: 0, most: 0 };
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();

  const instantiate = () => {
    const memory = new WebAssembly.Memory({ initial: 32 });
    let written = 0;
    const entry = (name, framed) => async (ptr, length) => {
      // A dropped instance is gone: what still runs on it is the bug.
      const bytes = new Uint8Array(memory.buffer, ptr, length).slice();
      const head = framed ? bytes.slice(4, 4 + new DataView(bytes.buffer).getUint32(0, true)) : bytes;
      state.most = Math.max(state.most, ++state.inside);
      try {
        const out = encoder.encode(JSON.stringify(await answer(name, JSON.parse(decoder.decode(head)))));
        const frame = framed ? new Uint8Array(4 + out.length) : out;
        if (framed) {
          new DataView(frame.buffer).setUint32(0, out.length, true);
          frame.set(out, 4);
        }
        new Uint8Array(memory.buffer, 65536, frame.length).set(frame);
        written = frame.length;
        return 65536;
      } finally {
        state.inside--;
      }
    };
    return {
      memory,
      soli_alloc: () => 1024,
      soli_response_len: () => written,
      soli_handle: entry("handle", true),
      soli_live: entry("live", false),
      soli_run_job: entry("job", false),
      soli_run_cron: entry("cron", false),
    };
  };

  globalThis.__soliStubs = {
    DurableObject: class {
      constructor(ctx, env) {
        this.ctx = ctx;
        this.env = env;
      }
    },
    wasmModule: null,
    initSync: () => {
      state.boots++;
      return instantiate();
    },
    mount: () => {},
    set_env: () => {},
    boot: () => {},
    glue: {},
    setHost: () => {},
    endSql: () => {},
    appFiles: [],
  };
  WebAssembly.promising = (f) => f;
  const imports = /^(import .*|export \{ SoliSqlObject \} .*)$/gm;
  const names = Object.keys(globalThis.__soliStubs).join(", ");
  const module = `const { ${names} } = globalThis.__soliStubs;\n${source.replace(imports, "")}`;
  // The worker logs what it does; stdout is the test's.
  console.log = () => {};
  console.error = () => {};
  const worker = await import(`data:text/javascript,${encodeURIComponent(module)}`);
  return { worker, state };
}

export function say(line) {
  process.stdout.write(`${line}\n`);
}
