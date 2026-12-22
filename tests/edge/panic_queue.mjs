// A request that panics while others wait behind it: it alone is a 500, the
// others run on a fresh instance, and never two at once.
import { loadWorker, say } from "./worker_harness.mjs";

const { worker, state } = await loadWorker(async (_entry, head) => {
  await new Promise((resolve) => setTimeout(resolve, 5));
  if (head.path === "/panic") throw new WebAssembly.RuntimeError("unreachable");
  return { status: 200, headers: [] };
});
const get = async (path) => {
  try {
    return (await worker.default.fetch(new Request(`https://app.test${path}`), {}, {})).status;
  } catch (error) {
    return `threw ${error.name}`;
  }
};

const waiting = ["/a", "/panic", "/b", "/c"].map(get);
await new Promise((resolve) => setTimeout(resolve, 12));
// Arrives once the instance is gone, with /b and /c still in line.
waiting.push(get("/late"));
say(`answers: ${(await Promise.all(waiting)).join(" ")}`);
say(`boots: ${state.boots}`);
say(`most at once: ${state.most}`);
