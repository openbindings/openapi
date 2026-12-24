// Runs a wasm32-wasip1 test binary in Node.js, as a Cargo target runner. It gives the binary
// its arguments, environment, output, clock and random bytes, and nothing else. Node's own
// WASI module is not used: its fd_write can crash the process (seen on Node 22.23.0).
import { readFileSync, writeSync } from "node:fs";

const [file, ...args] = process.argv.slice(2);
const SUCCESS = 0, BAD_DESCRIPTOR = 8, UNSUPPORTED = 52;
const text = new TextEncoder();
const list = (strings) => strings.map((string) => text.encode(`${string}\0`));
const given = {
  args: list([file, ...args]),
  environ: list(Object.entries(process.env).map(([name, value]) => `${name}=${value}`)),
};
let memory;
const view = () => new DataView(memory.buffer);

const sizes = (entries) => (count, bytes) => {
  view().setUint32(count, entries.length, true);
  view().setUint32(bytes, entries.reduce((sum, entry) => sum + entry.length, 0), true);
  return SUCCESS;
};
const fill = (entries) => (pointers, bytes) => {
  for (const entry of entries) {
    view().setUint32(pointers, bytes, true);
    new Uint8Array(memory.buffer).set(entry, bytes);
    pointers += 4;
    bytes += entry.length;
  }
  return SUCCESS;
};

const calls = {
  args_sizes_get: sizes(given.args),
  args_get: fill(given.args),
  environ_sizes_get: sizes(given.environ),
  environ_get: fill(given.environ),
  clock_time_get(clock, _precision, at) {
    const now = clock === 0 ? BigInt(Date.now()) * 1_000_000n : process.hrtime.bigint();
    view().setBigUint64(at, now, true);
    return SUCCESS;
  },
  random_get(at, length) {
    crypto.getRandomValues(new Uint8Array(memory.buffer, at, length));
    return SUCCESS;
  },
  fd_write(descriptor, vectors, count, written) {
    if (descriptor !== 1 && descriptor !== 2) return BAD_DESCRIPTOR;
    let total = 0;
    for (let i = 0; i < count; i++) {
      const at = view().getUint32(vectors + 8 * i, true);
      const length = view().getUint32(vectors + 8 * i + 4, true);
      const bytes = new Uint8Array(memory.buffer, at, length);
      for (let done = 0; done < length;) done += writeSync(descriptor, bytes, done);
      total += length;
    }
    view().setUint32(written, total, true);
    return SUCCESS;
  },
  fd_prestat_get: () => BAD_DESCRIPTOR,
  proc_exit: (code) => process.exit(code),
};

const module = new WebAssembly.Module(readFileSync(file));
const wasi_snapshot_preview1 = Object.fromEntries(
  WebAssembly.Module.imports(module).map(({ name }) => [name, calls[name] ?? (() => UNSUPPORTED)]),
);
const instance = new WebAssembly.Instance(module, { wasi_snapshot_preview1 });
memory = instance.exports.memory;
instance.exports._start();
