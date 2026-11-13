import {afterEach,beforeEach,expect,it,vi} from 'vitest'
import {finalizeEvent,getPublicKey} from 'nostr-tools'
const rpc=vi.hoisted(()=>({call:vi.fn()}))
vi.mock('@/api/rpc-client',()=>({rpcClient:rpc}))
import {useMediaRegistrationBridge} from '../useMediaRegistrationBridge'
const origin='https://node.test:7778',key=new Uint8Array(32).fill(7)
const binding={version:2,appAudience:'app',nodeDid:'node',producer:getPublicKey(key),ownerId:'owner'}
const policy={interval_micros:60000000,price_sats:10,ownership_cap_sats:35},operation={binding,policy}
const content=JSON.stringify({domain:'archipelago.media-stream.approval.v1',action:'Prepare this exact film and metered rate',binding,policy})
const signature=(created_at=1100)=>finalizeEvent({kind:27241,created_at,tags:[['d','archipelago.media-stream.approval.v1']],content},key)
beforeEach(()=>{vi.clearAllMocks();vi.spyOn(Date,'now').mockReturnValue(1100000);rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?{appId:'indeedhub',appAudience:'app',nodeDid:'node',appOrigins:[origin],masterProtocol:'app-master-admission-v2'}:{state:'preparing'})})
afterEach(()=>vi.restoreAllMocks())
function fixture(){
  const child={postMessage:vi.fn()}
  const bridge=useMediaRegistrationBridge({appId:()=> 'indeedhub',appUrl:()=>origin,frameWindow:()=>child as any})
  const send=(extra:Record<string,unknown>,from=origin)=>bridge.handle({source:child,origin:from,data:{type:'archipelago-media-registration-request',id:'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',action:'metered-prepare',operation,...extra}} as any)
  return {bridge,child,send}
}
it('forwards exact producer-approved terms only from the installed frame',async()=>{
  const f=fixture(),producerEvent=signature()
  await f.send({producerEvent},'https://evil.test');expect(rpc.call).not.toHaveBeenCalled()
  await f.send({producerEvent,operation:{binding,policy:{...policy,price_sats:11}}})
  expect(rpc.call.mock.calls.some(([v])=>v.method==='media.stream.prepare')).toBe(false)
  await f.send({producerEvent})
  expect(rpc.call).toHaveBeenCalledWith({method:'media.stream.prepare',params:{binding,policy,producer_event:producerEvent},timeout:600000})
  expect(f.child.postMessage.mock.lastCall![0].result).toEqual({state:'preparing'});expect(f.bridge.request.value).toBeNull()
})
it('rejects expired and forged signatures before staging',async()=>{
  const f=fixture();await f.send({producerEvent:signature(799)})
  await f.send({producerEvent:{...signature(),sig:'00'.repeat(64)}})
  expect(rpc.call.mock.calls.some(([v])=>v.method==='media.stream.prepare')).toBe(false)
})
it('does not reply into a replaced frame after asynchronous validation',async()=>{
  const f=fixture();let release!:(value:unknown)=>void
  rpc.call.mockImplementationOnce(()=>new Promise(resolve=>{release=resolve}))
  const work=f.send({producerEvent:signature()});f.bridge.dispose()
  release({appId:'indeedhub',appAudience:'app',nodeDid:'node',appOrigins:[origin],masterProtocol:'app-master-admission-v2'})
  await work;expect(f.child.postMessage).not.toHaveBeenCalled();expect(rpc.call.mock.calls.some(([v])=>v.method==='media.stream.prepare')).toBe(false)
})
