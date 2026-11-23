// Run the harness Worker on workerd against local origin servers and record what the
// origins receive. Offline: the Worker's global fetch reaches only local addresses.
//
//   node run.mjs --workerd <binary> --generated <wasm-bindgen --target web output>
//                --out <directory> [--runs 3] [--calls 200] [--batches 5]
//
// Every credential here is an obviously fake test value.
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { spawn, execFileSync } from 'node:child_process';
import { parseArgs } from 'node:util';

const { values: options } = parseArgs({
  options: {
    workerd: { type: 'string' },
    generated: { type: 'string' },
    out: { type: 'string' },
    runs: { type: 'string', default: '3' },
    calls: { type: 'string', default: '200' },
    batches: { type: 'string', default: '5' },
  },
});
if (!options.workerd || !options.generated || !options.out) {
  throw new Error('Usage: node run.mjs --workerd <binary> --generated <dir> --out <dir> [--runs N] [--calls N] [--batches N]');
}
const RUNS = Number(options.runs);
const CALLS = Number(options.calls);
const BATCHES = Number(options.batches);
const OUT = path.resolve(options.out);
const GENERATED = path.resolve(options.generated);
const WORKER = path.join(import.meta.dirname, 'worker.mjs');
const KIND_31 = 'local.openapi-3.1.r3';
// Flags the client's Worker profile names that this workerd's date does not already
// imply; url_standard, fetch_standard_url, brotli_content_encoding and
// http_headers_getsetcookie are defaults by this date.
const COMPATIBILITY_DATE = '2026-04-10';
const COMPATIBILITY_FLAGS = ['enable_request_signal', 'no_nodejs_compat'];
const KEY = 'fake-key-0000';
const BEARER = 'fake-bearer-0000';
const STRICT = { fetch: 'strict' };
const HOST_MANAGED = { fetch: 'host-managed' };
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// Origins. Every request each receives is appended to one shared log, in arrival order.
const received = [];
const origins = {};
function startOrigin(name, route) {
  let connections = 0;
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (chunk) => chunks.push(chunk));
    req.on('end', () => {
      const body = Buffer.concat(chunks);
      const entry = {
        origin: name,
        connection: req.socket.harnessConnection,
        method: req.method,
        target: req.url,
        headers: pairs(req.rawHeaders),
        body: body.length ? body.toString('utf8') : null,
      };
      received.push(entry);
      route(entry, req, res);
    });
  });
  server.keepAliveTimeout = 60_000;
  server.on('connection', (socket) => {
    socket.harnessConnection = ++connections;
  });
  return new Promise((resolve) =>
    server.listen(0, '127.0.0.1', () => {
      origins[name] = { server, url: `http://127.0.0.1:${server.address().port}` };
      resolve();
    }),
  );
}
function pairs(raw) {
  const out = [];
  for (let n = 0; n < raw.length; n += 2) out.push([raw[n].toLowerCase(), raw[n + 1]]);
  return out;
}
const values = (entry, name) => (entry?.headers ?? []).filter(([n]) => n === name).map(([, v]) => v);
function reply(res, status, body, headers = {}) {
  res.writeHead(status, { 'content-type': 'application/json', ...headers });
  res.end(body);
}
const ITEM = '{"id":"item-17","n":9007199254740993,"tags":["a","b"]}';
function routeA(entry, req, res) {
  const { pathname } = new URL(entry.target, 'http://origin');
  if (pathname.startsWith('/things/')) return reply(res, 200, '{"thing":"ok","count":123456789012345678901234567890}');
  if (pathname === '/orders') return reply(res, 201, `{"accepted":true,"echo":${entry.body}}`);
  if (pathname === '/cross-307') return reply(res, 307, '', { location: `${origins.B.url}/landing?from=a` });
  if (pathname === '/same-307') return reply(res, 307, '', { location: '/landed?from=a' });
  if (pathname === '/landed') return reply(res, 200, '{"landed":"same-origin"}');
  if (pathname === '/secure') {
    return reply(res, 401, '{"error":"fake-response-text-should-not-leak"}', {
      'www-authenticate': 'ApiKey realm="fake-realm-should-not-leak"',
    });
  }
  if (pathname.startsWith('/missing/')) return reply(res, 404, '{"missing":true,"code":98765432109876543210}');
  if (/^\/r\d+\/items\/[^/]+$/.test(pathname) && req.method === 'GET') return reply(res, 200, ITEM);
  reply(res, 500, '{"unscripted":true}');
}
function routeB(entry, req, res) {
  if (entry.target.startsWith('/landing')) return reply(res, 200, `{"landed":"cross-origin","echo":${entry.body ?? 'null'}}`);
  reply(res, 500, '{"unscripted":true}');
}
// The resend probe origin. /drop ends the connection after reading the whole request,
// before any response byte. /ok?close answers with Connection: close; /ok?idle answers,
// keeps the connection open, then closes it 20 ms later while it sits idle in the pool.
function routeD(entry, req, res) {
  const url = new URL(entry.target, 'http://origin');
  if (url.pathname === '/ok' || url.pathname === '/echo') {
    reply(res, 200, '{"ok":true}', url.searchParams.has('close') ? { connection: 'close' } : {});
    if (url.searchParams.has('idle')) setTimeout(() => req.socket.end(), 20);
    return;
  }
  if (url.pathname === '/drop') return req.socket.destroy();
  reply(res, 500, '{"unscripted":true}');
}

// workerd.
function* walk(directory) {
  for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
    const file = path.join(directory, entry.name);
    if (entry.isDirectory()) yield* walk(file);
    else yield file;
  }
}
function writeConfig(directory, harness) {
  fs.rmSync(directory, { recursive: true, force: true });
  fs.mkdirSync(directory, { recursive: true });
  const modules = ['(name = "worker.mjs", esModule = embed "worker.mjs")'];
  if (harness) {
    fs.copyFileSync(WORKER, path.join(directory, 'worker.mjs'));
    fs.cpSync(GENERATED, path.join(directory, 'generated'), { recursive: true });
    for (const file of walk(path.join(directory, 'generated'))) {
      const name = path.relative(path.join(directory, 'generated'), file).split(path.sep).join('/');
      const embedded = JSON.stringify(`generated/${name}`);
      if (name.endsWith('.js')) modules.push(`(name = ${JSON.stringify(name)}, esModule = embed ${embedded})`);
      else if (name.endsWith('_bg.wasm')) modules.push(`(name = ${JSON.stringify(name)}, wasm = embed ${embedded})`);
    }
  } else {
    // The startup baseline: the same profile and network with no Wasm module.
    fs.writeFileSync(path.join(directory, 'worker.mjs'), "export default { fetch() { return new Response('ready'); } };\n");
  }
  fs.writeFileSync(
    path.join(directory, 'config.capnp'),
    `using Workerd = import "/workerd/workerd.capnp";
const config :Workerd.Config = (
  services = [
    (name = "main", worker = (
      modules = [${modules.join(', ')}],
      compatibilityDate = ${JSON.stringify(COMPATIBILITY_DATE)},
      compatibilityFlags = [${COMPATIBILITY_FLAGS.map((f) => JSON.stringify(f)).join(', ')}]
    )),
    # The Worker's global fetch: loopback addresses only, so every run stays offline.
    (name = "internet", network = (allow = ["local"]))
  ],
  sockets = [(name = "http", address = "127.0.0.1:0", http = (), service = "main")]
);
`,
  );
}
async function freePort() {
  const probe = net.createServer();
  await new Promise((resolve) => probe.listen(0, '127.0.0.1', resolve));
  const { port } = probe.address();
  await new Promise((resolve) => probe.close(resolve));
  return port;
}
async function startWorkerd(directory) {
  const port = await freePort();
  const started = performance.now();
  const child = spawn(options.workerd, ['serve', 'config.capnp', '--socket-addr', `http=127.0.0.1:${port}`], {
    cwd: directory,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let log = '';
  child.stdout.on('data', (bytes) => (log += bytes));
  child.stderr.on('data', (bytes) => (log += bytes));
  const base = `http://127.0.0.1:${port}`;
  for (let n = 0; n < 1000; n++) {
    if (child.exitCode !== null) throw new Error(`workerd exited: ${log}`);
    try {
      const response = await fetch(`${base}/ready`, { signal: AbortSignal.timeout(1000) });
      if (response.ok) {
        await response.text();
        return { child, base, readyMs: performance.now() - started, log: () => log };
      }
    } catch {}
    await sleep(5);
  }
  child.kill('SIGKILL');
  throw new Error(`workerd did not become ready: ${log}`);
}
async function stopWorkerd(worker) {
  if (worker.child.exitCode !== null) return;
  const exited = new Promise((resolve) => worker.child.once('exit', resolve));
  worker.child.kill('SIGTERM');
  await Promise.race([exited, sleep(5000).then(() => worker.child.kill('SIGKILL'))]);
}
async function job(worker, pathname, body) {
  const response = await fetch(worker.base + pathname, {
    method: 'POST',
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(300_000),
  });
  const text = await response.text();
  if (!response.ok) throw new Error(`${pathname} ${response.status}: ${text}\n${worker.log()}`);
  return JSON.parse(text);
}
// The workerd process's CPU seconds so far, as ps reports them (10 ms resolution).
function cpuSeconds(pid) {
  const text = execFileSync('ps', ['-o', 'time=', '-p', String(pid)], { encoding: 'utf8' }).trim();
  return text.split(':').reduce((total, part) => total * 60 + Number(part), 0);
}

// Checks.
const checks = [];
function check(proof, claim, ok, observed) {
  checks.push({ proof, claim, ok: Boolean(ok), ...(observed === undefined ? {} : { observed }) });
}
const context = (origin, names) =>
  JSON.stringify({
    security: names,
    credentials: { [origin]: Object.fromEntries(names.map((n) => [n, n === 'Bearer' ? BEARER : KEY])) },
  });

function proofDescription(origin) {
  const json = { content: { 'application/json': { schema: { type: 'object' } } } };
  const id = { name: 'id', in: 'path', required: true, schema: { type: 'string' } };
  const both = [{ ApiKey: [], Bearer: [] }];
  return JSON.stringify({
    openapi: '3.1.2',
    info: { title: 'Workerd harness', version: '1' },
    servers: [{ url: origin }],
    security: [{ ApiKey: [] }],
    components: {
      securitySchemes: {
        ApiKey: { type: 'apiKey', in: 'header', name: 'X-Api-Key' },
        Bearer: { type: 'http', scheme: 'bearer' },
      },
    },
    paths: {
      '/things/{id}': {
        get: {
          parameters: [id, { name: 'q', in: 'query', schema: { type: 'string' } }, { name: 'limit', in: 'query', schema: { type: 'integer' } }],
          responses: { 200: { description: 'A thing', ...json } },
        },
      },
      '/orders': { post: { requestBody: { required: true, ...json }, responses: { 201: { description: 'Accepted', ...json } } } },
      '/cross-307': { post: { security: both, requestBody: { required: true, ...json }, responses: { 200: { description: 'Landed', ...json } } } },
      '/same-307': { get: { security: both, responses: { 200: { description: 'Landed', ...json } } } },
      '/secure': { get: { responses: { 200: { description: 'Secret', ...json }, 401: { description: 'Unauthorized' } } } },
      '/missing/{id}': { get: { parameters: [id], responses: { 200: { description: 'Found', ...json }, 404: { description: 'Missing', ...json } } } },
    },
  });
}
function probeDescription(origin) {
  const ok = { 200: { description: 'OK', content: { 'application/json': { schema: true } } } };
  return JSON.stringify({
    openapi: '3.1.2',
    info: { title: 'Resend probe', version: '1' },
    servers: [{ url: origin }],
    paths: {
      '/ok': {
        get: {
          parameters: ['close', 'idle'].map((name) => ({ name, in: 'query', schema: { type: 'string' } })),
          responses: ok,
        },
      },
      '/echo': { post: { requestBody: { required: true, content: { 'application/json': { schema: true } } }, responses: ok } },
      '/drop': {
        get: { responses: ok },
        post: { requestBody: { required: true, content: { 'application/json': { schema: true } } }, responses: ok },
      },
    },
  });
}
// 150 collections, each with a GET by id and a POST: 300 operations.
function largeDescription(origin) {
  const paths = {};
  const item = { $ref: '#/components/schemas/Item' };
  for (let n = 0; n < 150; n++) {
    paths[`/r${n}/items/{id}`] = {
      get: {
        operationId: `getItem${n}`,
        summary: `Read one item of collection ${n}`,
        parameters: [
          { name: 'id', in: 'path', required: true, schema: { type: 'string', minLength: 1 } },
          { name: 'limit', in: 'query', schema: { type: 'integer', minimum: 1, maximum: 100 } },
          { name: 'cursor', in: 'query', schema: { type: 'string' } },
        ],
        responses: { 200: { description: 'The item', content: { 'application/json': { schema: item } } }, 404: { description: 'Missing' } },
      },
    };
    paths[`/r${n}/items`] = {
      post: {
        operationId: `createItem${n}`,
        summary: `Create an item in collection ${n}`,
        requestBody: { required: true, content: { 'application/json': { schema: { $ref: '#/components/schemas/NewItem' } } } },
        responses: { 201: { description: 'Created', content: { 'application/json': { schema: item } } } },
      },
    };
  }
  return JSON.stringify({
    openapi: '3.1.2',
    info: { title: 'Three hundred operations', version: '1' },
    servers: [{ url: origin }],
    security: [{ ApiKey: [] }],
    components: {
      securitySchemes: { ApiKey: { type: 'apiKey', in: 'header', name: 'X-Api-Key' } },
      schemas: {
        Item: {
          type: 'object',
          required: ['id', 'n'],
          properties: { id: { type: 'string' }, n: { type: 'integer' }, tags: { type: 'array', items: { type: 'string' } } },
        },
        NewItem: { type: 'object', required: ['n'], properties: { n: { type: 'integer' }, tags: { type: 'array', items: { type: 'string' } } } },
      },
    },
    paths,
  });
}

async function proofs(worker) {
  const A = origins.A.url;
  const B = origins.B.url;
  const D = origins.D.url;
  const description = proofDescription(A);
  const record = {};
  async function invoke(label, { binding, context: ctx = '', input = '', host = HOST_MANAGED, desc = description }) {
    received.length = 0;
    const result = await job(worker, '/invoke', { kind: KIND_31, description: desc, binding: JSON.stringify(binding), context: ctx, input, host });
    const requests = received.splice(0);
    record[label] = { binding, context: ctx ? JSON.parse(ctx) : null, input: input || null, host, result, received: requests };
    return { result, requests };
  }
  const keyOnly = context(A, ['ApiKey']);
  const both = context(A, ['ApiKey', 'Bearer']);

  // 1. GET with path and query parameters and a header API key.
  {
    const { result, requests } = await invoke('get', {
      binding: { path: '/things/{id}', method: 'get' },
      context: keyOnly,
      input: '{"path":{"id":"item 7/α"},"query":{"q":"a&b=c ~","limit":123456789012345678901234567890}}',
    });
    const [r] = requests;
    check(1, 'exactly one request reaches the origin', requests.length === 1, requests.length);
    check(1, 'GET at the expanded target, path and query encoded', r?.origin === 'A' && r.method === 'GET' && r.target === '/things/item%207%2F%CE%B1?q=a%26b%3Dc%20~&limit=123456789012345678901234567890', r?.target);
    check(1, 'the API key in X-Api-Key', values(r, 'x-api-key').join('|') === KEY);
    check(1, 'Accept names the declared response media', values(r, 'accept').join('|') === 'application/json', values(r, 'accept'));
    check(1, 'no content, no Authorization and no Cookie', r?.body === null && !values(r, 'authorization').length && !values(r, 'cookie').length);
    check(1, 'the value keeps its exact number', result.code === null && result.outputs.length === 1 && result.outputs[0] === '{"thing":"ok","count":123456789012345678901234567890}', result.outputs);
    check(1, 'one transport entry, admitted as host-managed replay', result.hops.length === 1 && result.hops[0].replayAssurance === 'HostManaged', result.hops.map((h) => h.replayAssurance));
  }

  // 2. POST with a JSON body and exact large numbers.
  {
    const body = '{"sku":"A-1","quantity":123456789012345678901234567890,"price":0.10000000000000000000000000001,"n":9007199254740993}';
    const { result, requests } = await invoke('post', { binding: { path: '/orders', method: 'post' }, context: keyOnly, input: `{"body":${body}}` });
    const [r] = requests;
    check(2, 'exactly one request reaches the origin', requests.length === 1, requests.length);
    check(2, 'POST /orders', r?.method === 'POST' && r.target === '/orders', r?.target);
    check(2, 'Content-Type application/json', values(r, 'content-type').join('|') === 'application/json', values(r, 'content-type'));
    check(2, 'the body is the exact JSON text', r?.body === body, r?.body);
    check(2, 'the 201 value keeps every number exactly', result.code === null && result.outputs[0] === `{"accepted":true,"echo":${body}}`, result.outputs);
  }

  // 3. Redirects the adapter follows itself.
  {
    const { result, requests } = await invoke('cross-origin-307', {
      binding: { path: '/cross-307', method: 'post' },
      context: both,
      input: '{"body":{"n":9007199254740993}}',
    });
    const [first, second] = requests;
    check(3, 'two requests: the first origin, then the second', requests.length === 2 && first.origin === 'A' && second.origin === 'B', requests.map((r) => r.origin));
    check(3, 'the first carries both credentials', values(first, 'x-api-key').join('|') === KEY && values(first, 'authorization').join('|') === `Bearer ${BEARER}`);
    check(3, 'the second origin receives the repeated POST at the Location', second?.method === 'POST' && second.target === '/landing?from=a' && second.body === '{"n":9007199254740993}', second && [second.method, second.target, second.body]);
    check(3, 'no credential reaches the second origin', second && !values(second, 'x-api-key').length && !values(second, 'authorization').length && !values(second, 'cookie').length, second && second.headers.map(([n]) => n));
    check(3, 'the adapter saw the 307 and sent the next hop itself', result.hops.length === 2 && result.hops[0].status === 307 && result.hops[1].status === 200 && result.hops[1].target === `${B}/landing?from=a`, result.hops.map((h) => [h.status, h.target]));
    check(3, 'the followed hop carries no credential header', result.hops[1] && !result.hops[1].headerNames.includes('x-api-key') && !result.hops[1].headerNames.includes('authorization'), result.hops[1]?.headerNames);
    check(3, 'the second origin answer is the value', result.code === null && result.outputs[0] === '{"landed":"cross-origin","echo":{"n":9007199254740993}}', result.outputs);
  }
  {
    const { result, requests } = await invoke('same-origin-307', { binding: { path: '/same-307', method: 'get' }, context: both });
    const [first, second] = requests;
    check(3, 'same origin: two requests to the first origin', requests.length === 2 && first.origin === 'A' && second.origin === 'A' && second.target === '/landed?from=a', requests.map((r) => [r.origin, r.target]));
    check(3, 'same origin: the followed request keeps both credentials', values(second, 'x-api-key').join('|') === KEY && values(second, 'authorization').join('|') === `Bearer ${BEARER}`);
    check(3, 'same origin: the value', result.code === null && result.outputs[0] === '{"landed":"same-origin"}', result.outputs);
  }

  // 4. A first-request 401.
  const secure = { binding: { path: '/secure', method: 'get' }, context: keyOnly };
  const leaks = ['fake-realm-should-not-leak', 'fake-response-text-should-not-leak', KEY];
  {
    const { result, requests } = await invoke('first-401-fetch-host-managed', secure);
    check(4, 'Fetch, host-managed: one request carrying the key reaches the origin', requests.length === 1 && values(requests[0], 'x-api-key').join('|') === KEY);
    check(4, 'Fetch, host-managed: the 401 is an ordinary non-2xx, not a challenge, because the outcome records HostManaged', result.code === 'openbindings.openapi.status' && result.data === null && result.hops[0]?.replayAssurance === 'HostManaged', [result.code, result.hops[0]?.replayAssurance]);
  }
  {
    const { result, requests } = await invoke('first-401-fetch-strict', { ...secure, host: STRICT });
    check(4, 'Fetch, strict: nothing reaches the origin', requests.length === 0, requests.length);
    check(4, 'Fetch, strict: the call refuses before dispatch', result.code === 'ERR_REFUSED' && result.hops.length === 1 && result.hops[0].dispatch === 'NotDispatched', [result.code, result.hops[0]]);
  }
  {
    const scripted = {
      scripted: {
        status: 401,
        headers: [
          ['content-type', 'application/json'],
          ['www-authenticate', 'ApiKey realm="fake-realm-should-not-leak"'],
        ],
        body: '{"error":"fake-response-text-should-not-leak"}',
      },
    };
    const { result, requests } = await invoke('first-401-scripted-no-replay', { ...secure, host: scripted });
    const data = result.data ?? '';
    check(4, 'Scripted no-replay host in workerd: no network request', requests.length === 0, requests.length);
    check(4, 'Scripted no-replay host in workerd: CONTEXT_REQUIRED asking for the origin credential again', result.code === 'CONTEXT_REQUIRED' && data.includes(A) && data.includes('ApiKey') && result.hops[0]?.replayAssurance === 'NoReplayDeclared', [result.code, result.hops[0]?.replayAssurance]);
    check(4, 'Scripted no-replay host in workerd: the challenge holds no response text, realm or credential', leaks.every((leak) => !data.includes(leak)));
  }

  // 5. Final non-2xx responses.
  {
    const missing = { binding: { path: '/missing/{id}', method: 'get' }, context: keyOnly, input: '{"path":{"id":"gone"}}' };
    const unmapped = await invoke('unmapped-404', missing);
    check(5, 'unmapped 404: one request, openbindings.openapi.status, no data', unmapped.requests.length === 1 && unmapped.requests[0].target === '/missing/gone' && unmapped.result.code === 'openbindings.openapi.status' && unmapped.result.data === null && unmapped.result.outputs.length === 0, unmapped.result.code);
    const mapped = await invoke('failure-404', { ...missing, binding: { ...missing.binding, failure: ['404'] } });
    check(5, 'failure ["404"]: success with the 404 content, number exact', mapped.result.code === null && mapped.result.outputs.length === 1 && mapped.result.outputs[0] === '{"missing":true,"code":98765432109876543210}', mapped.result.outputs);
  }

  // 6. Does workerd's fetch send a request again? Fresh and pooled: the origin reads the
  // whole request, then ends the connection before any response byte, on a new
  // connection (the previous response closed its own) or on a pooled one. Idle-closed:
  // the origin closed the pooled connection while it sat idle, before the next request.
  const probes = [];
  {
    const desc = probeDescription(D);
    const primes = { fresh: '{"query":{"close":"1"}}', pooled: '', 'idle-closed': '{"query":{"idle":"1"}}' };
    for (const method of ['get', 'post']) {
      for (const [scenario, primeInput] of Object.entries(primes)) {
        const label = `${method}-${scenario}`;
        const prime = await invoke(`resend-prime-${label}`, { desc, binding: { path: '/ok', method: 'get' }, input: primeInput });
        if (scenario === 'idle-closed') await sleep(250);
        const target = scenario === 'idle-closed' ? (method === 'get' ? '/ok' : '/echo') : '/drop';
        const probe = await invoke(`resend-${label}`, {
          desc,
          binding: { path: target, method },
          input: method === 'post' ? '{"body":{"n":1}}' : '',
        });
        probes.push({
          method: method.toUpperCase(),
          scenario,
          target,
          primedOn: prime.requests[0]?.connection,
          receipts: probe.requests.length,
          receivedOnConnections: probe.requests.map((r) => r.connection),
          code: probe.result.code,
          transportEntries: probe.result.hops.length,
          replayAssurance: probe.result.hops[0]?.replayAssurance ?? null,
        });
        if (target === '/drop') {
          check(6, `${method.toUpperCase()} ${scenario}: the adapter reports an exchange failure from its single transport entry`, probe.result.code === 'ERR_EXECUTION_FAILED' && probe.result.hops.length === 1, [probe.result.code, probe.result.hops.length]);
        }
      }
    }
  }
  return { record, probes };
}

async function pullLarge(worker) {
  const description = largeDescription(origins.A.url);
  const started = performance.now();
  const pulled = await job(worker, '/pull', { kind: KIND_31, description });
  const pullMs = performance.now() - started;
  const saved = JSON.parse(pulled.document);
  const [binding, entry] = Object.entries(saved.bindings).find(([, b]) => b.data.path === '/r17/items/{id}' && b.data.method === 'get');
  check(7, 'the pull offers all 300 operations', pulled.added === 300 && Object.keys(saved.operations).length === 300, pulled.added);
  return {
    document: pulled.document,
    operation: entry.operation,
    binding,
    operations: Object.keys(saved.operations).length,
    complete: pulled.complete,
    descriptionBytes: Buffer.byteLength(description),
    documentBytes: Buffer.byteLength(pulled.document),
    pullMsExternal: pullMs,
  };
}

const LANES = [
  ['binding', 'fetch'],
  ['operation', 'fetch'],
  ['prepared', 'fetch'],
  ['plain', 'fetch'],
  ['binding', 'scripted'],
  ['operation', 'scripted'],
  ['prepared', 'scripted'],
];
async function measure(directory, large) {
  const A = origins.A.url;
  const runs = [];
  for (let run = 0; run < RUNS; run++) {
    const worker = await startWorkerd(directory);
    try {
      received.length = 0;
      const cold = await job(worker, '/cold', {
        document: large.document,
        operation: large.operation,
        binding: large.binding,
        context: context(A, ['ApiKey']),
        input: '{"path":{"id":"item-17"},"query":{"limit":25}}',
        scripted: { scripted: { status: 200, headers: [['content-type', 'application/json']], body: ITEM } },
      });
      const coldRequests = received.splice(0);
      check(7, `run ${run + 1}: the four cold-path calls succeed, one origin request each`, cold.outcomes.every((o) => o === 'ok') && coldRequests.length === 4, [cold.outcomes, coldRequests.length]);
      if (run === 0) {
        const [r] = coldRequests;
        check(7, 'the 300-operation call reaches the origin as GET /r17/items/item-17?limit=25 with its key', r?.method === 'GET' && r.target === '/r17/items/item-17?limit=25' && values(r, 'x-api-key').join('|') === KEY, r?.target);
      }
      const lanes = {};
      for (const [pathName, lane] of LANES) {
        const spec = {
          path: pathName,
          lane,
          calls: CALLS,
          url: `${A}/r17/items/item-17?limit=25`,
          headers: { 'x-api-key': KEY, accept: 'application/json' },
        };
        await job(worker, '/warm', spec);
        const batches = [];
        for (let b = 0; b < BATCHES; b++) {
          received.length = 0;
          const before = cpuSeconds(worker.child.pid);
          const result = await job(worker, '/warm', spec);
          const after = cpuSeconds(worker.child.pid);
          const requests = received.splice(0).length;
          batches.push({
            perCallMs: result.elapsedMs / result.calls,
            processCpuPerCallMs: ((after - before) * 1000) / result.calls,
            originRequests: requests,
            memoryBytes: result.memoryBytes,
          });
          check(7, `run ${run + 1} ${pathName}/${lane} batch ${b + 1}: ${lane === 'fetch' ? 'one origin request per call' : 'no origin request'}`, requests === (lane === 'fetch' ? CALLS : 0), requests);
        }
        lanes[`${pathName}/${lane}`] = batches;
      }
      runs.push({ readyMs: worker.readyMs, cold, lanes });
    } finally {
      await stopWorkerd(worker);
    }
  }
  return runs;
}
async function baselineStartup(directory) {
  const ready = [];
  for (let run = 0; run < RUNS; run++) {
    const worker = await startWorkerd(directory);
    ready.push(worker.readyMs);
    await stopWorkerd(worker);
  }
  return ready;
}

function stats(samples) {
  const sorted = [...samples].sort((a, b) => a - b);
  const middle = sorted.length >> 1;
  const median = sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
  const round = (x) => Math.round(x * 1000) / 1000;
  return { median: round(median), min: round(sorted[0]), max: round(sorted.at(-1)), n: sorted.length };
}
// The module without its name section, which carries function names only.
function withoutNames(bytes) {
  const kept = [bytes.subarray(0, 8)];
  let at = 8;
  const leb = () => {
    let value = 0;
    let shift = 0;
    for (;;) {
      const byte = bytes[at++];
      value += (byte & 0x7f) * 2 ** shift;
      shift += 7;
      if (byte < 0x80) return value;
    }
  };
  while (at < bytes.length) {
    const start = at;
    const id = bytes[at++];
    const size = leb();
    const end = at + size;
    let name = null;
    if (id === 0) {
      const length = leb();
      name = bytes.subarray(at, at + length).toString('utf8');
    }
    if (name !== 'name') kept.push(bytes.subarray(start, end));
    at = end;
  }
  return Buffer.concat(kept);
}

async function main() {
  fs.mkdirSync(OUT, { recursive: true });
  await startOrigin('A', routeA);
  await startOrigin('B', routeB);
  await startOrigin('D', routeD);
  const harnessDir = path.join(OUT, 'worker');
  const baselineDir = path.join(OUT, 'baseline');
  writeConfig(harnessDir, true);
  writeConfig(baselineDir, false);
  const wasm = fs.readFileSync(path.join(GENERATED, 'openapi_workerd_harness_bg.wasm'));
  const stripped = withoutNames(wasm);
  const results = {
    workerd: execFileSync(options.workerd, ['--version'], { encoding: 'utf8' }).trim(),
    // Timings are wall clock on a shared machine; its load is recorded beside them.
    host: { platform: `${os.platform()} ${os.arch()}`, cpus: os.cpus().length, node: process.version, loadAverageAtStart: os.loadavg() },
    compatibilityDate: COMPATIBILITY_DATE,
    compatibilityFlags: COMPATIBILITY_FLAGS,
    origins: Object.fromEntries(Object.entries(origins).map(([name, o]) => [name, o.url])),
    wasm: {
      bytes: wasm.length,
      gzipBytes: zlib.gzipSync(wasm, { level: 9 }).length,
      withoutNameSectionBytes: stripped.length,
      withoutNameSectionGzipBytes: zlib.gzipSync(stripped, { level: 9 }).length,
    },
  };
  try {
    const worker = await startWorkerd(harnessDir);
    try {
      const { record, probes } = await proofs(worker);
      results.proofs = record;
      results.resendProbes = probes;
      results.large = await pullLarge(worker);
    } finally {
      await stopWorkerd(worker);
      results.proofWorkerdLog = worker.log();
    }
    const { document, ...large } = results.large;
    results.large = large;
    results.measurements = await measure(harnessDir, { ...large, document });
    results.baselineReadyMs = await baselineStartup(baselineDir);
  } catch (error) {
    results.error = String(error.stack ?? error);
  } finally {
    for (const { server } of Object.values(origins)) {
      server.closeAllConnections();
      server.close();
    }
  }
  results.host.loadAverageAtEnd = os.loadavg();
  results.checks = checks;
  if (results.measurements) {
    const runs = results.measurements;
    const lanes = {};
    for (const [pathName, lane] of LANES) {
      const key = `${pathName}/${lane}`;
      const batches = runs.flatMap((run) => run.lanes[key]);
      lanes[key] = {
        perCallMs: stats(batches.map((b) => b.perCallMs)),
        perRunMedianPerCallMs: runs.map((run) => stats(run.lanes[key].map((b) => b.perCallMs)).median),
        processCpuPerCallMs: stats(batches.map((b) => b.processCpuPerCallMs)),
      };
    }
    results.summary = {
      startupReadyMs: { harness: stats(runs.map((r) => r.readyMs)), baseline: stats(results.baselineReadyMs) },
      cold: Object.fromEntries(
        ['instantiateMs', 'loadMs', 'firstCallMs', 'secondCallMs', 'firstBindingCallMs', 'secondBindingCallMs'].map((k) => [k, stats(runs.map((r) => r.cold[k]))]),
      ),
      coldMemoryBytes: runs.map((r) => r.cold.memoryBytes),
      warmMemoryBytes: runs.map((r) => Math.max(...Object.values(r.lanes).flat().map((b) => b.memoryBytes))),
      lanes,
      callsPerBatch: CALLS,
      batchesPerLanePerRun: BATCHES,
      runs: RUNS,
    };
  }
  const failed = checks.filter((c) => !c.ok);
  results.passed = !results.error && failed.length === 0;
  fs.writeFileSync(path.join(OUT, 'results.json'), JSON.stringify(results, null, 2) + '\n');
  console.log(JSON.stringify({ passed: results.passed, error: results.error, failed, wasm: results.wasm, resendProbes: results.resendProbes, large: results.large, summary: results.summary }, null, 2));
  if (!results.passed) process.exitCode = 1;
}
await main();
