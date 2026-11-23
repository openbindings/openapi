// Measure where a fresh isolate's first request goes, step by step, on workerd.
//
//   node coldstart.mjs --workerd <binary> --generated <wasm-bindgen output> --out <directory>
//                      [--runs 3] [--rounds 5] [--calls 200] [--batches 5]
//                      [--v8-flag <flag>]... [--trace] [--names <module with a name section>]
//                      [--warmup [--warmup-fill-random]] [--binding-only]
//
// Each run is a fresh workerd process: its first request runs the steps once (cold), a
// second request runs them again `rounds` times with fresh objects on compiled code
// (warm), then times batches of calls. Cold minus warm is what the isolate pays once.
// With --trace, one more process runs with V8's per-function compilation trace and the
// Worker's step marks, and the compiled functions are charged to steps and crates.
// With --warmup, the Worker runs the steps on a small document of its own when workerd
// loads it (warmup.mjs), and each run records how far that got; --warmup-fill-random
// gives that warm-up fixed bytes for random values. With --binding-only, the
// first request calls through the binding invoker alone: no operation schemas are prepared.
// Every credential here is an obviously fake test value.
import http from 'node:http';
import os from 'node:os';
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { parseArgs } from 'node:util';
import {
  KIND_31, writeConfig, startWorkerd, stopWorkerd, job, cpuSeconds, largeDescription, stats,
  withoutNames, functionNames,
} from './workerd.mjs';
import { attribute } from './trace.mjs';

const { values: options } = parseArgs({
  options: {
    workerd: { type: 'string' },
    generated: { type: 'string' },
    out: { type: 'string' },
    runs: { type: 'string', default: '3' },
    rounds: { type: 'string', default: '5' },
    calls: { type: 'string', default: '200' },
    batches: { type: 'string', default: '5' },
    'v8-flag': { type: 'string', multiple: true, default: [] },
    trace: { type: 'boolean', default: false },
    warmup: { type: 'boolean', default: false },
    'warmup-fill-random': { type: 'boolean', default: false },
    'binding-only': { type: 'boolean', default: false },
    names: { type: 'string' },
  },
});
if (!options.workerd || !options.generated || !options.out) {
  throw new Error('Usage: node coldstart.mjs --workerd <binary> --generated <dir> --out <dir> [options]');
}
const RUNS = Number(options.runs);
const OUT = path.resolve(options.out);
const GENERATED = path.resolve(options.generated);
const V8_FLAGS = options['v8-flag'];
const WARMUP = options.warmup && (options['warmup-fill-random'] ? 'fill' : true);
const KEY = 'fake-key-0000';
const ITEM = '{"id":"item-17","n":9007199254740993,"tags":["a","b"]}';
const STEPS = [
  'instantiate', 'setup', 'parse', 'validate', 'source', 'analyze', 'prepare',
  'prepared-scripted', 'prepared-fetch', 'binding-scripted', 'binding-fetch',
];
// Steps by the component whose code they run.
const OWNERS = {
  instantiate: 'host', setup: 'harness', parse: 'sdk', validate: 'sdk', source: 'sdk',
  analyze: 'adapter', prepare: 'sdk-evaluator', 'prepared-scripted': 'call', 'prepared-fetch': 'call',
  'binding-scripted': 'call', 'binding-fetch': 'call',
};

let originRequests = 0;
function startOrigin() {
  const server = http.createServer((req, res) => {
    req.resume();
    req.on('end', () => {
      originRequests++;
      const ok = /^\/r\d+\/items\/[^/?]+(\?|$)/.test(req.url) && req.method === 'GET';
      res.writeHead(ok ? 200 : 500, { 'content-type': 'application/json' });
      res.end(ok ? ITEM : '{"unscripted":true}');
    });
  });
  server.keepAliveTimeout = 60_000;
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server)));
}

// Pull the 300-operation description in a workerd process of its own, so no measured
// isolate has run any code before its first request.
async function pullLarge(origin, directory) {
  const worker = await startWorkerd(options.workerd, directory);
  try {
    const pulled = await job(worker, '/pull', { kind: KIND_31, description: largeDescription(origin) });
    const saved = JSON.parse(pulled.document);
    const [binding, entry] = Object.entries(saved.bindings).find(([, b]) => b.data.path === '/r17/items/{id}' && b.data.method === 'get');
    if (pulled.added !== 300) throw new Error(`the pull added ${pulled.added} operations`);
    return { document: pulled.document, binding, operation: entry.operation, documentBytes: Buffer.byteLength(pulled.document) };
  } finally {
    await stopWorkerd(worker);
  }
}

function coldJob(large, origin, marks) {
  return {
    document: large.document,
    operation: large.operation,
    binding: large.binding,
    context: JSON.stringify({ security: ['ApiKey'], credentials: { [origin]: { ApiKey: KEY } } }),
    input: '{"path":{"id":"item-17"},"query":{"limit":25}}',
    scripted: { scripted: { status: 200, headers: [['content-type', 'application/json']], body: ITEM } },
    marks,
    bindingOnly: options['binding-only'],
  };
}

async function measured(directory, large, origin) {
  const runs = [];
  for (let run = 0; run < RUNS; run++) {
    const loadBefore = os.loadavg()[0];
    const worker = await startWorkerd(options.workerd, directory);
    try {
      const body = coldJob(large, origin, false);
      const warmup = options.warmup ? await (await fetch(`${worker.base}/warmup-report`)).json() : undefined;
      originRequests = 0;
      const cpuBefore = cpuSeconds(worker.child.pid);
      const started = performance.now();
      const cold = await job(worker, '/cs-cold', body);
      const coldWallMs = performance.now() - started;
      const coldProcessCpuMs = (cpuSeconds(worker.child.pid) - cpuBefore) * 1000;
      if (originRequests !== (options['binding-only'] ? 1 : 2)) throw new Error(`the cold steps sent ${originRequests} origin requests`);
      const warm = await job(worker, '/cs-warm', { ...body, rounds: Number(options.rounds), calls: Number(options.calls), batches: Number(options.batches) });
      runs.push({ warmup, readyMs: worker.readyMs, coldWallMs, coldProcessCpuMs, cold: cold.cold, coldMemoryBytes: cold.memoryBytes, warm, loadAverage: [loadBefore, os.loadavg()[0]] });
    } finally {
      await stopWorkerd(worker);
    }
  }
  return runs;
}

async function traced(directory, large, origin, names) {
  const logFile = path.join(OUT, 'trace.log');
  const worker = await startWorkerd(options.workerd, directory, { logFile });
  try {
    const body = coldJob(large, origin, true);
    await job(worker, '/cs-cold', body);
    await job(worker, '/cs-warm', { ...body, rounds: 1, calls: 0, batches: 0 });
  } finally {
    await stopWorkerd(worker);
  }
  return attribute(fs.readFileSync(logFile, 'utf8'), names);
}

async function main() {
  fs.mkdirSync(OUT, { recursive: true });
  const server = await startOrigin();
  const origin = `http://127.0.0.1:${server.address().port}`;
  const results = {
    host: { platform: `${os.platform()} ${os.arch()}`, cpus: os.cpus().length, node: process.version, loadAverageAtStart: os.loadavg() },
    generated: GENERATED,
    v8Flags: V8_FLAGS,
    warmup: WARMUP,
    bindingOnly: options['binding-only'],
  };
  try {
    const wasm = fs.readFileSync(path.join(GENERATED, 'openapi_workerd_harness_bg.wasm'));
    const stripped = withoutNames(wasm);
    const brotli = (bytes) => zlib.brotliCompressSync(bytes, { params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 } }).length;
    results.wasm = {
      bytes: wasm.length,
      gzipBytes: zlib.gzipSync(wasm, { level: 9 }).length,
      brotliBytes: brotli(wasm),
      withoutNameSectionBytes: stripped.length,
      withoutNameSectionGzipBytes: zlib.gzipSync(stripped, { level: 9 }).length,
    };
    const pullDir = path.join(OUT, 'pull');
    const harnessDir = path.join(OUT, 'worker');
    const baselineDir = path.join(OUT, 'baseline');
    writeConfig(pullDir, { generated: GENERATED });
    writeConfig(harnessDir, { generated: GENERATED, v8Flags: V8_FLAGS, warmup: WARMUP });
    writeConfig(baselineDir);
    const large = await pullLarge(origin, pullDir);
    results.document = { bytes: large.documentBytes, operation: large.operation, binding: large.binding };
    results.runs = await measured(harnessDir, large, origin);
    const baseline = [];
    for (let run = 0; run < RUNS; run++) {
      const worker = await startWorkerd(options.workerd, baselineDir);
      baseline.push(worker.readyMs);
      await stopWorkerd(worker);
    }
    results.baselineReadyMs = baseline;
    if (options.trace) {
      const traceDir = path.join(OUT, 'trace');
      writeConfig(traceDir, { generated: GENERATED, v8Flags: [...V8_FLAGS, '--trace-wasm-compilation-times'], warmup: WARMUP });
      const names = functionNames(fs.readFileSync(options.names ?? path.join(GENERATED, 'openapi_workerd_harness_bg.wasm')));
      results.trace = await traced(traceDir, large, origin, names);
    }
  } catch (error) {
    results.error = String(error.stack ?? error);
  } finally {
    server.closeAllConnections();
    server.close();
  }
  results.host.loadAverageAtEnd = os.loadavg();
  if (results.runs) {
    const runs = results.runs;
    const present = STEPS.filter((step) => runs[0].cold[step] !== undefined);
    const cold = Object.fromEntries(present.map((step) => [step, stats(runs.map((r) => r.cold[step]))]));
    // Each run's warm cost of a step is the median over its warm rounds.
    const warm = Object.fromEntries(
      present.filter((step) => step !== 'instantiate').map((step) => [step, stats(runs.map((r) => stats(r.warm.rounds.map((w) => w[step])).median))]),
    );
    const sum = (row, steps) => steps.reduce((total, step) => total + (row[step] ?? 0), 0);
    // Through the first call that reaches the origin: the operation path's prepared call,
    // or with --binding-only the binding invoker's.
    const firstRequest = options['binding-only']
      ? ['instantiate', 'setup', 'parse', 'validate', 'source', 'analyze', 'binding-scripted', 'binding-fetch']
      : STEPS.slice(0, STEPS.indexOf('prepared-fetch') + 1);
    const byOwner = (row) => {
      const out = {};
      for (const step of firstRequest) out[OWNERS[step]] = (out[OWNERS[step]] ?? 0) + (row[step] ?? 0);
      return out;
    };
    results.summary = {
      steps: present,
      cold,
      warm,
      firstRequestMs: {
        cold: stats(runs.map((r) => sum(r.cold, firstRequest))),
        warm: stats(runs.map((r) => {
          const medians = Object.fromEntries(firstRequest.slice(1).map((s) => [s, stats(r.warm.rounds.map((w) => w[s])).median]));
          return sum(medians, firstRequest);
        })),
      },
      coldByOwner: Object.fromEntries(Object.keys(byOwner(runs[0].cold)).map((owner) => [owner, stats(runs.map((r) => byOwner(r.cold)[owner]))])),
      coldWallMs: stats(runs.map((r) => r.coldWallMs)),
      coldProcessCpuMs: stats(runs.map((r) => r.coldProcessCpuMs)),
      readyMs: stats(runs.map((r) => r.readyMs)),
      baselineReadyMs: stats(results.baselineReadyMs),
      perCallMs: Object.fromEntries(
        Object.keys(runs[0].warm.batches).map((key) => [key, stats(runs.flatMap((r) => r.warm.batches[key]))]),
      ),
      memoryBytes: { cold: runs.map((r) => r.coldMemoryBytes), warm: runs.map((r) => r.warm.memoryBytes) },
      loadAverage: runs.map((r) => r.loadAverage),
    };
    if (results.trace) {
      results.summary.compile = Object.fromEntries(
        results.trace.segments.filter((s) => s.step.startsWith('cold:') || s.step === 'start').map((s) => [s.step, { liftoffMs: s.liftoff.us / 1000, functions: s.liftoff.count, bodyBytes: s.liftoff.bodyBytes, turbofanMs: s.turbofan.us / 1000, turbofanFunctions: s.turbofan.count }]),
      );
      results.summary.coldCompileByCrate = Object.fromEntries(
        Object.entries(results.trace.coldCrates).sort((a, b) => b[1].us - a[1].us).map(([crate, e]) => [crate, { liftoffMs: e.us / 1000, functions: e.count, bodyBytes: e.bodyBytes }]),
      );
    }
  }
  fs.writeFileSync(path.join(OUT, 'results.json'), JSON.stringify(results, null, 2) + '\n');
  console.log(JSON.stringify({ error: results.error, wasm: results.wasm, document: results.document, summary: results.summary }, null, 2));
  if (results.error) process.exitCode = 1;
}
await main();
