// The harness Worker behind a warm-up that runs at module evaluation, when workerd loads
// the Worker and before any request, as a Workers deployment would at isolate startup.
// The warm-up runs the first-request steps on a small document of its own in a second
// instance of the same compiled module (a second copy of the generated bindings under
// warm/), then leaves that instance idle. Code V8 compiled for it stays with the module,
// so the first request's instance starts with that code compiled, but with none of its
// state.
// Workers forbid random values, timers and I/O outside a request, so a step that needs
// one fails here; the report says which step failed, and whether a request for random
// values was refused. The source is analyzed before the document is validated, so a
// failed validation does not keep the analysis from warming.
//
// With `fillRandom` (warmup-options.mjs), random values requested during the warm-up are
// filled with a fixed byte instead, so the whole warm-up runs. That is a measurement of
// what a warm-up could save, not a recommendation: only the discarded warm-up instance
// sees those values, but whether to feed any code non-random values is not this
// harness's call. The serving instance seeds itself inside its first request as usual.
import wasmModule from './openapi_workerd_harness_bg.wasm';
import * as warm from './warm/openapi_workerd_harness.js';
import worker from './worker.mjs';
import { fillRandom } from './warmup-options.mjs';

const KIND = 'local.openapi-3.1.r3';
const ORIGIN = 'http://warm.invalid';
const ITEM = '{"id":"w","n":1}';
// A two-operation OpenAPI description and the saved document a pull of it gives: the
// same code paths as any document of the kind, on a document unlike the one served.
function smallParts() {
  const description = {
    openapi: '3.1.2',
    info: { title: 'Warm-up', version: '1' },
    servers: [{ url: ORIGIN }],
    security: [{ ApiKey: [] }],
    components: { securitySchemes: { ApiKey: { type: 'apiKey', in: 'header', name: 'X-Api-Key' } } },
    paths: {
      '/items/{id}': {
        get: {
          operationId: 'getItem',
          parameters: [
            { name: 'id', in: 'path', required: true, schema: { type: 'string', minLength: 1 } },
            { name: 'limit', in: 'query', schema: { type: 'integer', minimum: 1 } },
          ],
          responses: { 200: { description: 'The item', content: { 'application/json': { schema: { type: 'object' } } } } },
        },
      },
      '/items': {
        post: {
          operationId: 'createItem',
          requestBody: { required: true, content: { 'application/json': { schema: { type: 'object' } } } },
          responses: { 201: { description: 'Created', content: { 'application/json': { schema: { type: 'object' } } } } },
        },
      },
    },
  };
  const input = {
    type: 'object',
    properties: {
      path: { type: 'object', properties: { id: { type: 'string' } }, required: ['id'], additionalProperties: false },
      query: { type: 'object', properties: { limit: { type: 'integer' } }, required: [], additionalProperties: false },
    },
    required: ['path'],
    additionalProperties: false,
  };
  const data = { document: description };
  const document = {
    openbindings: '0.2.0',
    operations: { getItem: { input } },
    sources: { api: { kind: KIND, data } },
    bindings: { getItem: { operation: 'getItem', source: 'api', data: { path: '/items/{id}', method: 'get' } } },
  };
  return { document: JSON.stringify(document), data: JSON.stringify(data) };
}

export const report = { ran: [], failed: null, error: null, randomValues: null, randomCaller: null, memoryBytes: null };
// Record whether the platform refused random values during the warm-up, why, and the
// Wasm frames that asked (named when the module keeps its name section).
const getRandomValues = crypto.getRandomValues.bind(crypto);
crypto.getRandomValues = (array) => {
  if (fillRandom) {
    report.randomValues ??= 'filled with a fixed byte';
    return array.fill(0x5a);
  }
  try {
    return getRandomValues(array);
  } catch (error) {
    if (report.randomValues === null) {
      report.randomValues = String(error);
      const limit = Error.stackTraceLimit;
      Error.stackTraceLimit = 40;
      report.randomCaller = (new Error().stack ?? '').split('\n').filter((line) => line.includes('wasm')).slice(0, 25);
      Error.stackTraceLimit = limit;
    }
    throw error;
  }
};
// The warm-up instance stays referenced by its bindings module for the isolate's life,
// so its linear memory is reported too.
let exports;
async function warmUp() {
  const step = async (name, run) => {
    await run();
    report.ran.push(name);
  };
  try {
    await step('instantiate', () => {
      exports = warm.initSync({ module: wasmModule });
    });
    const context = JSON.stringify({ security: ['ApiKey'], credentials: { [ORIGIN]: { ApiKey: 'fake-key-0000' } } });
    const scripted = JSON.stringify({ scripted: { status: 200, headers: [['content-type', 'application/json']], body: ITEM } });
    const small = smallParts();
    await step('setup', () => warm.cs_setup(small.document, 'getItem', 'getItem', context, '{"path":{"id":"w"},"query":{"limit":2}}', scripted));
    await step('parse', () => warm.cs_parse());
    // The source is analyzed before the document is validated, so a validation that
    // cannot run here does not keep the analysis from running.
    await step('source-unchecked', () => warm.cs_source_unchecked(KIND, small.data));
    await step('analyze', () => warm.cs_analyze());
    await step('validate', () => warm.cs_validate());
    await step('source', () => warm.cs_source());
    await step('prepare', () => warm.cs_prepare());
    for (const path of ['prepared', 'binding']) {
      await step(`${path}-scripted`, async () => {
        const outcome = await warm.cs_call(path, 'scripted');
        if (outcome !== 'ok') throw new Error(outcome);
      });
    }
  } catch (error) {
    report.failed = ['instantiate', 'setup', 'parse', 'source-unchecked', 'analyze', 'validate', 'source', 'prepare', 'prepared-scripted', 'binding-scripted'][report.ran.length];
    report.error = String(error);
  }
}
await warmUp();
report.memoryBytes = exports?.memory.buffer.byteLength ?? null;
crypto.getRandomValues = getRandomValues;

export default {
  async fetch(request, env, context) {
    if (new URL(request.url).pathname === '/warmup-report') return Response.json(report);
    return worker.fetch(request, env, context);
  },
};
