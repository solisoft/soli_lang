// SoliLiveObject of edge/js/worker.js: every socket runs `connect`, and the
// instance goes a while after its last socket does. The runtime's storage,
// alarm and sockets are stubbed.
import { loadWorker, say } from "./worker_harness.mjs";

const frames = [];
let failing = false;
const { worker } = await loadWorker(async (_entry, input) => {
  frames.push(`${input.op}${input.query ? `?${input.query}` : ""}`);
  if (failing) throw new WebAssembly.RuntimeError("unreachable");
  const id = "sess-1:tally";
  return {
    instance: { id, component: "tally", last_html: `<p>${input.query ?? ""}</p>` },
    messages: [JSON.stringify({ type: "Patch", from: input.op })],
  };
});

class Socket {
  readyState = 1;
  received = [];
  serializeAttachment(value) {
    this.meta = value;
  }
  deserializeAttachment() {
    return this.meta;
  }
  send(data) {
    if (this.readyState !== 1) throw new TypeError("Can't call WebSocket send() after close().");
    this.received.push(JSON.parse(data).type);
  }
  close() {
    this.readyState = 3;
  }
}
globalThis.WebSocketPair = class {
  0 = new Socket();
  1 = new Socket();
};
// Node's Response refuses a 101.
globalThis.Response = class {
  constructor(_body, init) {
    this.status = init.status;
  }
};

const stored = new Map();
const accepted = [];
let alarm = null;
const ctx = {
  acceptWebSocket: (socket) => accepted.push(socket),
  // A closed socket stays listed for a while.
  getWebSockets: () => [...accepted],
  storage: {
    get: async (key) => stored.get(key),
    put: async (key, value) => void stored.set(key, value),
    deleteAll: async () => stored.clear(),
    setAlarm: async (at) => void (alarm = at),
    deleteAlarm: async () => void (alarm = null),
  },
};
const object = new worker.SoliLiveObject(ctx, {});
const open = async (query) => {
  await object.fetch(
    new Request(`https://app.test/live/socket/tally${query}`, {
      headers: { "x-soli-live-component": "tally", "x-soli-live-session": "sess-1" },
    }),
  );
  return accepted.at(-1);
};
const close = async (socket) => {
  socket.readyState = 2;
  await object.webSocketClose(socket, 1001);
};
const seconds = () => (alarm === null ? "none" : Math.round((alarm - Date.now()) / 1000));

const first = await open("?id=1");
const second = await open("?id=2");
say(`frames: ${frames.join(" ")}`);
say(`second socket: ${second.received.join(" ")}`);
say(`kept: ${stored.get("instance").last_html}`);

await close(first);
say(`one left, alarm: ${seconds()}`);
await object.webSocketMessage(second, JSON.stringify({ type: "event", event: "add" }));
say(`event to the one left: ${second.received.at(-1)}`);
await close(second);
say(`none left, alarm: ${seconds()}`);

// Back within the grace: the instance is still there, and stays.
const third = await open("?id=3");
say(`back, alarm: ${seconds()}, last frame: ${frames.at(-1)}`);
await object.alarm();
say(`an alarm with a socket open keeps: ${stored.size}`);
await object.webSocketError(third);
await close(third);
await object.alarm();
say(`after the grace: ${stored.size}`);

// A socket whose `connect` panics never opened: the clock starts again.
await close(await open("?id=4"));
failing = true;
await open("?id=5").catch(() => {});
say(`failed connect, alarm: ${seconds()}`);
