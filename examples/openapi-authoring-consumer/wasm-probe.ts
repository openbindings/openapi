import { pullSource, authorSource, liveClientOwners, liveSdkOwners } from './wasm/openapi_authoring_consumer.js';
function assert(value: unknown, message: string): asserts value { if (!value) throw new Error(message); }
const document=`{"openapi":"3.1.2","x-exact":9007199254740993,"paths":{"/雪~a/b":{"get":{"operationId":"雪.query"}}}}`;
// Both source carriers: the description as JSON text, and embedded as an object. The
// embedded form is built as text, so its exact number never becomes a JavaScript Number.
const data=JSON.stringify({document});
const carriers=[data, `{"document":${document}}`];
type Pulled = {
  additions: { bindings?: Record<string, { operation: string; data: { path: string; method: string } }> };
  report: { exhaustive: boolean; added: { binding: string }[]; omitted?: { item?: string; details?: { target?: string } }[] };
};
const pointer = (path: string, method: string) => `/paths/${path.replace(/~/g, '~0').replace(/\//g, '~1')}/${method}`;
// Every target the pull reports, added or omitted, by its operation pointer, with its key.
function targets(result: Pulled): { target: string; key?: string }[] {
  const added = Object.values(result.additions.bindings ?? {}).map(b => ({ target: pointer(b.data.path, b.data.method), key: b.operation }));
  const omitted = (result.report.omitted ?? []).map(o => ({ target: o.details?.target ?? '', key: o.item?.replace(/^operations\//, '') }));
  return [...added, ...omitted];
}
async function main() {
  for (const carrier of carriers) {
    const result = JSON.parse(await pullSource(carrier, false)) as Pulled;
    const reported = targets(result);
    assert(result.report.exhaustive && reported.length === 1 && reported[0].target === '/paths/~1雪~0a~1b/get', 'target changed');
    // The offered key fits the OpenBindings key grammar without changing case.
    assert(reported[0].key === '_.query', 'operation key changed');
    // Exact values cross as text; JSON.parse is used only on representable metadata.
    const authored = await authorSource(carrier, '/paths/~1雪~0a~1b/get');
    assert(authored.includes('9007199254740993'),'exact value rounded');
    assert(authored.includes('catalog.lookup'),'author key lost');
  }
  try { await pullSource(data,true); throw new Error('cancellation ignored'); }
  catch (e: unknown) { assert(String(e).includes('cancelled'),'wrong refusal'); }
  const localConflict = JSON.stringify({document:JSON.stringify({openapi:'3.1.2',paths:{'/x':{
    $ref:'#/components/pathItems/P',get:{operationId:'outer'},future:true}},
    components:{pathItems:{P:{get:{operationId:'inner'},post:{operationId:'create'},future:null}}}})});
  const repaired = JSON.parse(await pullSource(localConflict,false)) as Pulled;
  const neighbors = targets(repaired);
  assert(repaired.report.exhaustive && neighbors.length===2 && neighbors.some(t=>t.target==='/paths/~1x/post'),'method conflict hid neighbor or chose a winner');
  assert((await authorSource(localConflict,'/paths/~1x/post')).includes('catalog.lookup'),'repaired target cannot be authored');
  const before=[liveClientOwners(),liveSdkOwners()];
  for(let i=0;i<1000;i++) { const value=await pullSource(data,false); assert(targets(JSON.parse(value)).some(t => t.target === '/paths/~1雪~0a~1b/get'),'lost output after owners released'); }
  assert(liveClientOwners()===before[0] && liveSdkOwners()===before[1], 'storage owner growth');
  console.log(JSON.stringify({host:'Node/Wasm',carriers:carriers.length,cycles:1000,clientOwnerDelta:liveClientOwners()-before[0],sdkOwnerDelta:liveSdkOwners()-before[1],exactAuthoring:true,preCancelled:true,methodConflictLocality:true}));
}
void main().catch((e: unknown)=>{throw e;});
