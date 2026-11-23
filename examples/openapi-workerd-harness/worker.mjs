// The harness Worker. Jobs arrive as JSON whose JSON payloads are strings, so exact
// numbers reach Rust as text and never pass through a JavaScript Number.
import wasmModule from './openapi_workerd_harness_bg.wasm';
import { initSync, invoke_binding, pull_source, load, call } from './openapi_workerd_harness.js';

let exports;
// Instantiation runs inside the first request so it can be timed; the module itself is
// compiled when workerd loads the Worker.
function instantiate() {
  if (!exports) exports = initSync({ module: wasmModule });
}
const memoryBytes = () => (exports ? exports.memory.buffer.byteLength : 0);
const text = (body) => new Response(body, { headers: { 'content-type': 'application/json' } });

async function cold(job) {
  const started = performance.now();
  instantiate();
  const instantiated = performance.now();
  load(job.document, job.operation, job.binding, job.context, job.input, JSON.stringify(job.scripted));
  const loaded = performance.now();
  const first = await call('operation', 'fetch');
  const firstDone = performance.now();
  const second = await call('operation', 'fetch');
  const secondDone = performance.now();
  // The binding path's provider has its own source cache, so its first call analyzes
  // the source again, now with compiled code: that call minus the next is the analysis.
  const firstBinding = await call('binding', 'fetch');
  const firstBindingDone = performance.now();
  const secondBinding = await call('binding', 'fetch');
  const secondBindingDone = performance.now();
  return Response.json({
    instantiateMs: instantiated - started,
    loadMs: loaded - instantiated,
    firstCallMs: firstDone - loaded,
    secondCallMs: secondDone - firstDone,
    firstBindingCallMs: firstBindingDone - secondDone,
    secondBindingCallMs: secondBindingDone - firstBindingDone,
    outcomes: [first, second, firstBinding, secondBinding],
    memoryBytes: memoryBytes(),
  });
}

// Sequential calls, timed together: performance.now() advances in 1 ms steps here.
async function warm(job) {
  const started = performance.now();
  for (let n = 0; n < job.calls; n++) {
    if (job.path === 'plain') {
      const response = await fetch(job.url, { headers: job.headers, redirect: 'manual' });
      await response.arrayBuffer();
      if (response.status !== 200) throw new Error(`plain fetch status ${response.status}`);
    } else {
      const outcome = await call(job.path, job.lane);
      if (outcome !== 'ok') throw new Error(`${job.path} on ${job.lane}: ${outcome}`);
    }
  }
  const elapsed = performance.now() - started;
  return Response.json({ elapsedMs: elapsed, calls: job.calls, memoryBytes: memoryBytes() });
}

export default {
  async fetch(request) {
    const { pathname } = new URL(request.url);
    if (pathname === '/ready') return new Response('ready');
    try {
      const job = await request.json();
      switch (pathname) {
        case '/invoke':
          instantiate();
          return text(await invoke_binding(job.kind, job.description, job.binding, job.context ?? '', job.input ?? '', JSON.stringify(job.host)));
        case '/pull':
          instantiate();
          return text(await pull_source(job.kind, job.description));
        case '/cold':
          return await cold(job);
        case '/warm':
          return await warm(job);
        default:
          return new Response('unknown job', { status: 404 });
      }
    } catch (error) {
      return Response.json({ error: String(error), stack: error?.stack }, { status: 500 });
    }
  },
};
