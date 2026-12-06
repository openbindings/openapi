// The harness Worker. Jobs arrive as JSON whose JSON payloads are strings, so exact
// numbers reach Rust as text and never pass through a JavaScript Number.
import wasmModule from './openapi_workerd_harness_bg.wasm';
import {
  initSync, invoke_binding, pull_source, load, call,
  cs_setup, cs_parse, cs_validate, cs_source, cs_analyze, cs_prepare, cs_call, cs_reset,
} from './openapi_workerd_harness.js';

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

// The steps of a first request, each timed alone, in this order. A round that is not
// the isolate's first runs the same steps with fresh objects on compiled code. With
// `marks`, each step boundary is logged, so a run with V8's compilation trace can charge
// each compiled function to the step that compiled it. With `bindingOnly`, no operation
// is prepared and only the binding invoker calls, so no value is validated.
const STEP_CALLS = [
  ['prepared', 'scripted'],
  ['prepared', 'fetch'],
  ['binding', 'scripted'],
  ['binding', 'fetch'],
];
const stepCalls = (job) => (job.bindingOnly ? STEP_CALLS.filter(([path]) => path === 'binding') : STEP_CALLS);
async function steps(job, name, first) {
  const row = {};
  let last = performance.now();
  const lap = (step) => {
    row[step] = performance.now() - last;
    if (job.marks) console.log(`MARK ${name}:${step}`);
    last = performance.now();
  };
  if (first) {
    instantiate();
    lap('instantiate');
  }
  cs_setup(job.document, job.operation, job.binding, job.context, job.input, JSON.stringify(job.scripted));
  lap('setup');
  cs_parse();
  lap('parse');
  cs_validate();
  lap('validate');
  cs_source();
  lap('source');
  await cs_analyze();
  lap('analyze');
  if (!job.bindingOnly) {
    cs_prepare();
    lap('prepare');
  }
  for (const [path, lane] of stepCalls(job)) {
    const outcome = await cs_call(path, lane);
    if (outcome !== 'ok') throw new Error(`${name} ${path}/${lane}: ${outcome}`);
    lap(`${path}-${lane}`);
  }
  return row;
}
// The isolate's first request: the steps once, from an uninstantiated module.
async function coldSteps(job) {
  if (exports) throw new Error('the module is already instantiated');
  if (job.marks) console.log('MARK start');
  const cold = await steps(job, 'cold', true);
  return Response.json({ cold, memoryBytes: memoryBytes() });
}
// After the first request: the steps again `rounds` times with fresh objects, then
// batches of sequential calls on the last round's objects.
async function warmSteps(job) {
  const rounds = [];
  for (let n = 0; n < job.rounds; n++) {
    cs_reset();
    rounds.push(await steps(job, `warm${n + 1}`, false));
  }
  const batches = {};
  for (const [path, lane] of stepCalls(job)) {
    const key = `${path}-${lane}`;
    batches[key] = [];
    for (let b = 0; b < job.batches; b++) {
      const started = performance.now();
      for (let n = 0; n < job.calls; n++) {
        const outcome = await cs_call(path, lane);
        if (outcome !== 'ok') throw new Error(`${key}: ${outcome}`);
      }
      batches[key].push((performance.now() - started) / job.calls);
    }
  }
  return Response.json({ rounds, batches, memoryBytes: memoryBytes() });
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
          return text(await invoke_binding(job.kind, job.description, job.binding, job.context ?? '', job.input ?? '', JSON.stringify(job.host), job.host.directLoopbackOrigin));
        case '/pull':
          instantiate();
          return text(await pull_source(job.kind, job.description));
        case '/cold':
          return await cold(job);
        case '/warm':
          return await warm(job);
        case '/cs-cold':
          return await coldSteps(job);
        case '/cs-warm':
          return await warmSteps(job);
        default:
          return new Response('unknown job', { status: 404 });
      }
    } catch (error) {
      return Response.json({ error: String(error), stack: error?.stack }, { status: 500 });
    }
  },
};
