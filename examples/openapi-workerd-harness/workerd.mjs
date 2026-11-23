// What run.mjs and coldstart.mjs share: the workerd config, starting and stopping
// workerd, posting jobs to the Worker, the 300-operation description and statistics.
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { spawn, execFileSync } from 'node:child_process';

export const KIND_31 = 'local.openapi-3.1.r3';
// Flags the client's Worker profile names that this workerd's date does not already
// imply; url_standard, fetch_standard_url, brotli_content_encoding and
// http_headers_getsetcookie are defaults by this date.
export const COMPATIBILITY_DATE = '2026-04-10';
export const COMPATIBILITY_FLAGS = ['enable_request_signal', 'no_nodejs_compat'];
export const WORKER = path.join(import.meta.dirname, 'worker.mjs');
export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function* walk(directory) {
  for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
    const file = path.join(directory, entry.name);
    if (entry.isDirectory()) yield* walk(file);
    else yield file;
  }
}
// A workerd config in `directory` serving the harness Worker built in `generated`, or,
// without it, a Worker with no Wasm module. `v8Flags` go to V8 as workerd passes them;
// a Workers deployment cannot set any. With `warmup`, the main module is warmup.mjs,
// which also loads a second copy of the generated bindings under warm/; `warmup: 'fill'`
// fills the warm-up's random values with a fixed byte (see warmup.mjs). `worker` serves
// another Worker module in place of worker.mjs, for a scratch prototype.
export function writeConfig(directory, { generated, v8Flags = [], warmup = false, worker = WORKER } = {}) {
  fs.rmSync(directory, { recursive: true, force: true });
  fs.mkdirSync(directory, { recursive: true });
  const modules = ['(name = "worker.mjs", esModule = embed "worker.mjs")'];
  if (generated) {
    fs.copyFileSync(worker, path.join(directory, 'worker.mjs'));
    fs.cpSync(generated, path.join(directory, 'generated'), { recursive: true });
    if (warmup) {
      fs.copyFileSync(path.join(import.meta.dirname, 'warmup.mjs'), path.join(directory, 'warmup.mjs'));
      fs.writeFileSync(path.join(directory, 'warmup-options.mjs'), `export const fillRandom = ${warmup === 'fill'};\n`);
      modules.unshift('(name = "warmup.mjs", esModule = embed "warmup.mjs")');
      modules.push('(name = "warmup-options.mjs", esModule = embed "warmup-options.mjs")');
    }
    for (const file of walk(path.join(directory, 'generated'))) {
      const name = path.relative(path.join(directory, 'generated'), file).split(path.sep).join('/');
      const embedded = JSON.stringify(`generated/${name}`);
      if (name.endsWith('.js')) {
        modules.push(`(name = ${JSON.stringify(name)}, esModule = embed ${embedded})`);
        if (warmup) modules.push(`(name = ${JSON.stringify(`warm/${name}`)}, esModule = embed ${embedded})`);
      } else if (name.endsWith('_bg.wasm')) modules.push(`(name = ${JSON.stringify(name)}, wasm = embed ${embedded})`);
    }
  } else {
    // The startup baseline: the same profile and network with no Wasm module.
    fs.writeFileSync(path.join(directory, 'worker.mjs'), "export default { fetch() { return new Response('ready'); } };\n");
  }
  const flags = v8Flags.length ? `,\n  v8Flags = [${v8Flags.map((f) => JSON.stringify(f)).join(', ')}]` : '';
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
  sockets = [(name = "http", address = "127.0.0.1:0", http = (), service = "main")]${flags}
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
// Start workerd on `directory`'s config and wait until the Worker answers. With `logFile`,
// stdout and stderr share one descriptor in that file, so V8's trace lines and the
// Worker's console lines keep their order.
export async function startWorkerd(binary, directory, { logFile } = {}) {
  const port = await freePort();
  const started = performance.now();
  const fd = logFile ? fs.openSync(logFile, 'w') : null;
  const child = spawn(binary, ['serve', 'config.capnp', '--socket-addr', `http=127.0.0.1:${port}`], {
    cwd: directory,
    stdio: fd === null ? ['ignore', 'pipe', 'pipe'] : ['ignore', fd, fd],
  });
  if (fd !== null) fs.closeSync(fd);
  let log = '';
  child.stdout?.on('data', (bytes) => (log += bytes));
  child.stderr?.on('data', (bytes) => (log += bytes));
  const readLog = () => (logFile ? fs.readFileSync(logFile, 'utf8') : log);
  const base = `http://127.0.0.1:${port}`;
  for (let n = 0; n < 1000; n++) {
    if (child.exitCode !== null) throw new Error(`workerd exited: ${readLog()}`);
    try {
      const response = await fetch(`${base}/ready`, { signal: AbortSignal.timeout(1000) });
      if (response.ok) {
        await response.text();
        return { child, base, readyMs: performance.now() - started, log: readLog };
      }
    } catch {}
    await sleep(5);
  }
  child.kill('SIGKILL');
  throw new Error(`workerd did not become ready: ${readLog()}`);
}
export async function stopWorkerd(worker) {
  if (worker.child.exitCode !== null) return;
  const exited = new Promise((resolve) => worker.child.once('exit', resolve));
  worker.child.kill('SIGTERM');
  await Promise.race([exited, sleep(5000).then(() => worker.child.kill('SIGKILL'))]);
}
export async function job(worker, pathname, body) {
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
export function cpuSeconds(pid) {
  const text = execFileSync('ps', ['-o', 'time=', '-p', String(pid)], { encoding: 'utf8' }).trim();
  return text.split(':').reduce((total, part) => total * 60 + Number(part), 0);
}

// 150 collections, each with a GET by id and a POST: 300 operations.
export function largeDescription(origin) {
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

export function stats(samples) {
  const sorted = [...samples].sort((a, b) => a - b);
  const middle = sorted.length >> 1;
  const median = sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
  const round = (x) => Math.round(x * 1000) / 1000;
  return { median: round(median), min: round(sorted[0]), max: round(sorted.at(-1)), n: sorted.length };
}
// A module's sections in order, each as [id, custom section name or null, start, end].
function sections(bytes) {
  const out = [];
  let at = 8;
  const leb = () => {
    let value = 0;
    let shift = 0;
    for (;;) {
      if (at >= bytes.length) throw new Error('truncated module');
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
    out.push([id, name, start, end]);
    at = end;
  }
  return out;
}
// The module without its name section, which carries function names only.
export function withoutNames(bytes) {
  const kept = [bytes.subarray(0, 8)];
  for (const [, name, start, end] of sections(bytes)) if (name !== 'name') kept.push(bytes.subarray(start, end));
  return Buffer.concat(kept);
}
// Each function index's name from the module's name section, if it has one.
export function functionNames(bytes) {
  const names = new Map();
  const found = sections(bytes).find(([, name]) => name === 'name');
  if (!found) return names;
  let at = found[2] + 1;
  const leb = () => {
    let value = 0;
    let shift = 0;
    for (;;) {
      if (at >= bytes.length) throw new Error('truncated module');
      const byte = bytes[at++];
      value += (byte & 0x7f) * 2 ** shift;
      shift += 7;
      if (byte < 0x80) return value;
    }
  };
  leb(); // section size
  const nameLength = leb();
  at += nameLength; // section name
  while (at < found[3]) {
    const id = bytes[at++];
    const size = leb();
    const end = at + size;
    if (id === 1) {
      for (let count = leb(); count > 0; count--) {
        const index = leb();
        const length = leb();
        names.set(index, bytes.subarray(at, at + length).toString('utf8'));
        at += length;
      }
    }
    at = end;
  }
  return names;
}
