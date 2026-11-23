// Read V8's per-function compilation trace (--trace-wasm-compilation-times) together
// with the Worker's step marks: each compiled function is charged to the step whose mark
// follows it, and to the crate its name says it belongs to.

// The crate a Rust symbol's code belongs to, by the first project or library crate its
// demangled name mentions, so a generic instantiated for a crate's types counts as that crate's.
const CRATES = [
  ['openbindings_openapi', 'adapter'],
  ['dynamic_openapi_client_fetch', 'client-fetch'],
  ['dynamic_openapi_client', 'client'],
  ['openbindings_json_schema_evaluator', 'sdk-evaluator'],
  ['openbindings_invocation', 'sdk-invocation'],
  ['openbindings_kind_description', 'sdk-kind'],
  ['openbindings_source_pull', 'sdk-pull'],
  ['openbindings_schema_comparison', 'sdk-schema-comparison'],
  ['openbindings_internal_schema', 'sdk-internal-schema'],
  ['openbindings_internal_json', 'sdk-internal-json'],
  ['openbindings_context', 'sdk-context'],
  ['openbindings', 'sdk'],
  ['openapi_workerd_harness', 'harness'],
  ['jsonschema', 'jsonschema'],
  ['referencing', 'referencing'],
  ['fancy_regex', 'regex'],
  ['regex_automata', 'regex'],
  ['regex_syntax', 'regex'],
  ['regex', 'regex'],
  ['aho_corasick', 'regex'],
  ['serde_json', 'serde_json'],
  ['serde', 'serde'],
  ['fluent_uri', 'uri'],
  ['url', 'url'],
  ['idna', 'url'],
  ['email_address', 'jsonschema-formats'],
  ['uuid_simd', 'jsonschema-formats'],
  ['bytecount', 'jsonschema-formats'],
  ['num_cmp', 'jsonschema-formats'],
  ['hashbrown', 'hashbrown'],
  ['ahash', 'hashbrown'],
  ['wasm_bindgen', 'wasm-bindgen'],
  ['js_sys', 'wasm-bindgen'],
  ['web_sys', 'wasm-bindgen'],
  ['dlmalloc', 'std'],
  ['alloc', 'std'],
  ['core', 'std'],
  ['std', 'std'],
];
const CRATE_PATTERNS = CRATES.map(([token, crate]) => [new RegExp(`(^|[^A-Za-z0-9_])${token}(\\[[0-9a-f]+\\])?::`), crate]);
function crateOf(name) {
  if (!name) return 'unnamed';
  for (const [pattern, crate] of CRATE_PATTERNS) if (pattern.test(name)) return crate;
  return 'other';
}

// Charge each compiled function in the trace to the step whose mark follows it, and to
// its crate. Liftoff compiles on the calling thread when a function first runs; TurboFan
// recompiles hot functions on background threads.
export function charged(log, names) {
  const segments = [];
  let current = { step: 'startup', liftoff: { count: 0, us: 0, bodyBytes: 0 }, turbofan: { count: 0, us: 0 }, crates: {} };
  const line = /^Compiled function [^#]*#(\d+) using (\w+), took (\d+(?:\.\d+)?) (μs|ms)[^;]*; bodysize (\d+)/;
  for (const text of log.split('\n')) {
    if (text.startsWith('MARK ')) {
      current.until = text.slice(5);
      segments.push(current);
      current = { step: text.slice(5), liftoff: { count: 0, us: 0, bodyBytes: 0 }, turbofan: { count: 0, us: 0 }, crates: {} };
      continue;
    }
    const m = line.exec(text);
    if (!m) continue;
    const us = Number(m[3]) * (m[4] === 'ms' ? 1000 : 1);
    if (m[2] === 'Liftoff') {
      current.liftoff.count++;
      current.liftoff.us += us;
      current.liftoff.bodyBytes += Number(m[5]);
      const crate = crateOf(names.get(Number(m[1])));
      const entry = (current.crates[crate] ??= { count: 0, us: 0, bodyBytes: 0 });
      entry.count++;
      entry.us += us;
      entry.bodyBytes += Number(m[5]);
    } else {
      current.turbofan.count++;
      current.turbofan.us += us;
    }
  }
  segments.push(current);
  return segments;
}

// The trace's segments, each named by the mark that ends it ("cold:parse" holds what
// parse compiled), and the cold steps' Liftoff compilation summed by crate.
export function attribute(log, names) {
  const segments = charged(log, names).map(({ until, liftoff, turbofan, crates }) => ({ step: until ?? 'after', liftoff, turbofan, crates }));
  const coldCrates = {};
  for (const segment of segments) {
    if (!segment.step.startsWith('cold:')) continue;
    for (const [crate, entry] of Object.entries(segment.crates)) {
      const total = (coldCrates[crate] ??= { count: 0, us: 0, bodyBytes: 0 });
      total.count += entry.count;
      total.us += entry.us;
      total.bodyBytes += entry.bodyBytes;
    }
  }
  return { segments, coldCrates };
}
