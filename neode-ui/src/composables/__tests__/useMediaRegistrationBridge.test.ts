import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
const rpc = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: rpc }))
import { webcrypto } from 'node:crypto'
import { installedOriginMatches, useMediaRegistrationBridge } from '../useMediaRegistrationBridge'

const intent = { version: 1 as const, requestId: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', nonce: 'a'.repeat(64),
  appAudience: 'fixture-installed-app', nodeDid: 'did:key:fixture', producer: 'b'.repeat(64), projectId: 'project',
  priceSats: 15, viewingSeconds: 3600, createdAt: 1000, expiresAt: 1600 }
const selection = { relative_path: 'Movies/film.mp4', payment_methods: ['cashu'] }
const installed = { appId: 'indeedhub', appAudience: intent.appAudience, nodeDid: intent.nodeDid, appOrigins: ['https://node.test:7778'] }
let sequence = 1
const id = () => `bbbbbbbb-bbbb-4bbb-8bbb-${String(sequence++).padStart(12, '0')}`
function fixture() {
  const child = { postMessage: vi.fn() }
  const bridge = useMediaRegistrationBridge({ appId: () => 'indeedhub', appUrl: () => 'https://node.test:7778/browse', frameWindow: () => child as unknown as Window })
  const send = (action: string, extra: Record<string, unknown> = {}, origin = 'https://node.test:7778', source: unknown = child) => bridge.handle({
    data: { type: 'archipelago-media-registration-request', id: id(), action, intent, ...extra }, origin, source,
  } as MessageEvent)
  return { child, bridge, send }
}
beforeEach(() => {
  localStorage.clear(); vi.clearAllMocks(); sequence = 1
  vi.spyOn(Date, 'now').mockReturnValue(1100_000)
  vi.stubGlobal('crypto', { randomUUID: id })
  rpc.call.mockImplementation(async ({ method }) => method === 'media.registration.context' ? installed : { requestId: intent.requestId, contentId: 'registered_fixture' })
})
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals() })

describe('native Cloud registration ownership and interrupted operation boundary', () => {
  it('persists and resumes the same secure approval on LAN HTTP without randomUUID', async () => {
    vi.stubGlobal('crypto', { getRandomValues: webcrypto.getRandomValues.bind(webcrypto) })
    const f = fixture(); await f.send('select'); f.bridge.approve(selection)
    const approved = f.child.postMessage.mock.lastCall![0].result
    expect(approved.approvalId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
    f.bridge.dispose()
    const resumed = fixture(); await resumed.send('resume')
    expect(resumed.child.postMessage.mock.lastCall![0].result).toEqual(approved)
    resumed.bridge.dispose()
  })

  it('ignores other windows/origins and checks installer scope before showing Cloud selection', async () => {
    const f = fixture()
    await f.send('select', {}, 'https://evil.test'); await f.send('select', {}, undefined, {})
    expect(rpc.call).not.toHaveBeenCalled(); expect(f.bridge.request.value).toBeNull()
    rpc.call.mockResolvedValue({ ...installed, appAudience: 'other-install' })
    await f.send('select')
    expect(f.bridge.request.value).toBeNull()
    expect(f.child.postMessage.mock.lastCall?.[0].error).toContain('installed IndeeHub')
  })
  it('saves exact owner approval before signature and never prepares changed file/terms', async () => {
    const f = fixture(); await f.send('select')
    expect(localStorage.length).toBe(0)
    f.bridge.approve(selection)
    const approved = f.child.postMessage.mock.lastCall![0].result
    expect(localStorage.length).toBe(1)
    expect(f.bridge.phase.value).toBe('signing')
    await f.send('submit', { selection: { ...selection, relative_path: 'private.mp4' }, approvalId: approved.approvalId })
    expect(rpc.call.mock.calls.filter(([v]) => v.method === 'media.registration.prepare')).toHaveLength(0)
    await f.send('submit', { selection, approvalId: approved.approvalId, producerEvent: { ...approved.event, pubkey: intent.producer, content: '{}' } })
    expect(rpc.call.mock.calls.filter(([v]) => v.method === 'media.registration.prepare')).toHaveLength(0)
  })
  it('resumes the exact saved event after reload and expiry without a new selection or timestamp', async () => {
    const first = fixture(); await first.send('select'); first.bridge.approve(selection)
    const original = first.child.postMessage.mock.lastCall![0].result
    first.bridge.dispose()
    vi.mocked(Date.now).mockReturnValue(1700_000)
    const resumed = fixture(); await resumed.send('resume')
    expect(resumed.child.postMessage.mock.lastCall![0].result).toEqual(original)
    const signed = { ...original.event, pubkey: intent.producer, id: 'c'.repeat(64), sig: 'd'.repeat(128) }
    await resumed.send('submit', { selection, approvalId: original.approvalId, producerEvent: signed })
    expect(rpc.call.mock.calls.filter(([v]) => v.method === 'media.registration.prepare')).toHaveLength(1)
    expect(resumed.bridge.request.value).toBeNull()
    await resumed.send('complete')
    expect(localStorage.length).toBe(0)
    await resumed.send('complete')
    expect(resumed.child.postMessage.mock.lastCall![0].result.completed).toBe(true)
  })
  it('allows same-operation signer cancellation retry but rejects replacement pending terms', async () => {
    const f = fixture(); await f.send('select'); f.bridge.approve(selection)
    const original = f.child.postMessage.mock.lastCall![0].result
    await f.send('resume')
    expect(f.child.postMessage.mock.lastCall![0].result).toEqual(original)
    await f.send('resume', { intent: { ...intent, priceSats: 99 } })
    expect(f.child.postMessage.mock.lastCall![0].error).toBeTruthy()
    expect(f.bridge.request.value!.intent.priceSats).toBe(15)
  })
  it('does not authorize preparation when owner approval cannot be persisted', async () => {
    const f = fixture(); await f.send('select')
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('storage full') })
    f.bridge.approve(selection)
    expect(f.bridge.phase.value).toBe('select')
    expect(f.bridge.error.value).toBe('storage full')
    expect(f.child.postMessage).not.toHaveBeenCalled()
  })
  it('reserves validation and cannot restore a cancelled selection after its response arrives', async () => {
    const f=fixture(); let release!:(value:unknown)=>void
    const implementation=rpc.call.getMockImplementation()!
    rpc.call.mockImplementationOnce(()=>new Promise(resolve=>{release=resolve}))
    const work=f.send('select')
    expect(f.bridge.isBusy()).toBe(true)
    f.bridge.cancel()
    release(await implementation({method:'media.registration.context'})); await work
    expect(f.bridge.request.value).toBeNull();expect(f.bridge.isBusy()).toBe(false)
  })
  it('recovers resolution approval across reload and cannot use it to prepare a file', async () => {
    vi.mocked(Date.now).mockReturnValue(1700_000)
    vi.stubGlobal('crypto', { getRandomValues: webcrypto.getRandomValues.bind(webcrypto) })
    const first = fixture(); await first.send('resolve')
    expect(first.bridge.phase.value).toBe('resolve')
    first.bridge.approveResolution()
    const original = first.child.postMessage.mock.lastCall![0].result
    expect(original.event.kind).toBe(27237)
    first.bridge.dispose()
    vi.mocked(Date.now).mockReturnValue(1900_000)
    const next = fixture(); await next.send('resolve')
    expect(next.child.postMessage.mock.lastCall![0].result).toEqual(original)
    const signed = { ...original.event, pubkey: intent.producer, id: 'c'.repeat(64), sig: 'd'.repeat(128) }
    await next.send('submit', { selection, approvalId: original.approvalId, producerEvent: signed })
    expect(rpc.call.mock.calls.filter(([v]) => v.method === 'media.registration.prepare')).toHaveLength(0)
    await next.send('resolve-submit', { approvalId: original.approvalId, producerEvent: signed })
    expect(rpc.call.mock.calls.filter(([v]) => v.method === 'media.registration.resolve')).toHaveLength(1)
    await next.send('complete')
    expect(localStorage.length).toBe(0)
  })

})

describe('installed registration origin mapping',()=>{
 it('keeps mapped loopback origins on the actual dashboard hostname and configured port',()=>{
  const actual=new URL(window.location.href);actual.port='7778'
  expect(installedOriginMatches(actual.origin,`${actual.protocol}//127.0.0.1:7778`)).toBe(true)
  expect(installedOriginMatches('http://foreign.test:7778','http://127.0.0.1:7778')).toBe(false)
  expect(installedOriginMatches(actual.origin,`${actual.protocol}//127.0.0.1:7779`)).toBe(false)
 })
})

describe('native saved-master v2 confirmation boundary',()=>{
  const binding={version:2,appAudience:intent.appAudience,nodeDid:intent.nodeDid,producer:intent.producer,ownerId:'owner',
    asset:{projectId:intent.projectId,contentId:'master',file:'projects/project/file/original.mp4',backendScopeId:'backend',revision:{configuration:'config',authority:'owner'}},sha256:'c'.repeat(64),sizeBytes:'4'}
  const operation={intent,binding,paymentMethods:['cashu']}
  beforeEach(()=>{rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?{...installed,masterProtocol:'app-master-admission-v2'}:
    method==='media.master.resolve'?{protocol:'app-master-admission-v2',binding,paymentMethods:['cashu']}:{version:2,binding,registration:{requestId:intent.requestId}})})
  it('signs the selected subset of methods confirmed by the installed node',async()=>{
    const f=fixture(), selected={...operation,paymentMethods:['lightning']}
    rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?{...installed,masterProtocol:'app-master-admission-v2'}:{binding,paymentMethods:['cashu','lightning']})
    await f.send('master-approve',{operation:selected})
    expect(f.bridge.request.value?.masterOperation?.paymentMethods).toEqual(['lightning'])
    f.bridge.approve()
    expect(JSON.parse(f.child.postMessage.mock.lastCall![0].result.event.content).operation.paymentMethods).toEqual(['lightning'])
  })
  it.each([['lightning','cashu'],['cashu','cashu'],['onchain'],[]])('rejects malformed receiving selection %j',async(...methods)=>{
    const f=fixture()
    await f.send('master-approve',{operation:{...operation,paymentMethods:methods}})
    expect(f.bridge.request.value).toBeNull()
    expect(f.child.postMessage.mock.lastCall![0].error).toBeTruthy()
  })
  it('resolves before pricing without approval and requires native confirmation before producing the signed-event template',async()=>{
    const f=fixture();await f.send('master-resolve',{ownerId:'owner',producer:intent.producer,asset:binding.asset})
    expect(f.child.postMessage.mock.lastCall![0].result.binding).toEqual(binding);expect(localStorage.length).toBe(0);expect(f.bridge.request.value).toBeNull()
    await f.send('master-approve',{operation});expect(f.bridge.request.value?.masterOperation).toEqual(operation)
    expect(f.bridge.phase.value).toBe('select');expect(localStorage.length).toBe(0)
    expect(rpc.call.mock.calls.some(([v])=>v.method==='media.master.prepare')).toBe(false)
    f.bridge.approve();const approval=f.child.postMessage.mock.lastCall![0].result
    expect(approval.operation).toEqual(operation);expect(JSON.parse(approval.event.content).operation).toEqual(operation)
    expect(approval.event.kind).toBe(27238);expect(f.bridge.phase.value).toBe('signing')
    const signed={...approval.event,pubkey:intent.producer,id:'d'.repeat(64),sig:'e'.repeat(128)}
    await f.send('master-submit',{operation,approvalId:approval.approvalId,producerEvent:signed})
    expect(rpc.call.mock.calls.filter(([v])=>v.method==='media.master.prepare')).toHaveLength(1)
    expect(f.bridge.request.value).toBeNull()
  })
  it('uses the short resolve timeout only for an explicit revision review',async()=>{
    const f=fixture()
    await f.send('master-resolve',{ownerId:'owner',producer:intent.producer,asset:binding.asset})
    await f.send('master-resolve',{ownerId:'owner',producer:intent.producer,asset:binding.asset,fastReview:true})
    const calls=rpc.call.mock.calls.map(([v])=>v).filter(v=>v.method==='media.master.resolve')
    expect(calls[0].params).toEqual({ownerId:'owner',producer:intent.producer,asset:binding.asset})
    expect(calls[1].params).toEqual({ownerId:'owner',producer:intent.producer,asset:binding.asset,fastReview:true})
    await f.send('master-approve',{operation})
    const all=rpc.call.mock.calls.map(([v])=>v).filter(v=>v.method==='media.master.resolve')
    const last=all[all.length-1]
    expect(last?.params).toEqual({ownerId:'owner',producer:intent.producer,asset:binding.asset})
  })
  it.each(['price','source','owner'])('never substitutes changed %s on an approved retry',async field=>{
    const f=fixture();await f.send('master-approve',{operation});f.bridge.approve();const approval=f.child.postMessage.mock.lastCall![0].result
    f.bridge.dispose();const next=fixture(),changed=structuredClone(operation)
    if(field==='price')changed.intent.priceSats=99
    if(field==='source')changed.binding.asset.contentId='other'
    if(field==='owner')changed.binding.ownerId='other'
    await next.send('master-approve',{operation:changed});expect(next.child.postMessage.mock.lastCall![0].error).toBeTruthy()
    await next.send('master-approve',{operation});expect(next.child.postMessage.mock.lastCall![0].result).toEqual(approval)
    expect(rpc.call.mock.calls.some(([v])=>v.method==='media.master.prepare')).toBe(false)
  })
  it('refuses unsupported host and changed source before native approval',async()=>{
    const f=fixture();rpc.call.mockResolvedValue(installed);await f.send('master-approve',{operation})
    expect(f.bridge.request.value).toBeNull();expect(f.child.postMessage.mock.lastCall![0].error).toContain('does not offer')
    rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?{...installed,masterProtocol:'app-master-admission-v2'}:{binding:{...binding,sha256:'d'.repeat(64)},paymentMethods:['cashu']})
    await f.send('master-approve',{operation});expect(f.bridge.request.value).toBeNull();expect(localStorage.length).toBe(0)
  })
  it('cannot resurrect a cancelled metadata lookup or overlap it with another approval',async()=>{
    const f=fixture();let release!:(value:unknown)=>void
    rpc.call.mockImplementationOnce(()=>new Promise(resolve=>{release=resolve}))
    const work=f.send('master-approve',{operation});expect(f.bridge.isBusy()).toBe(true)
    await f.send('master-approve',{operation});expect(f.bridge.isBusy()).toBe(true)
    f.bridge.cancel();release({...installed,masterProtocol:'app-master-admission-v2'});await work
    expect(f.bridge.request.value).toBeNull();expect(f.bridge.isBusy()).toBe(false)
  })
  it('requires actual native proof-version support and binds current verification into explicit approval',async()=>{
    const f=fixture(),current={...binding,version:3,currentVerification:{kind:'owner-current-source-v1',verificationId:'verification',confirmationId:'confirmation',verifiedAt:1000},uploadCommandId:null,uploadReceiptId:null}
    await f.send('master-capabilities');expect(f.child.postMessage.mock.lastCall![0].result.proofVersions).toEqual([2])
    await f.send('master-approve',{operation:{...operation,binding:current}});expect(f.bridge.request.value).toBeNull()
    rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?{...installed,masterProtocol:'app-master-admission-v2',masterProofVersions:[2,3]}:{binding:current,paymentMethods:['cashu']})
    await f.send('master-capabilities');expect(f.child.postMessage.mock.lastCall![0].result.proofVersions).toEqual([2,3])
    await f.send('master-approve',{operation:{...operation,binding:current}});expect(localStorage.length).toBe(0)
    f.bridge.approve();const approved=f.child.postMessage.mock.lastCall![0].result
    expect(JSON.parse(approved.event.content).operation.binding.currentVerification.kind).toBe('owner-current-source-v1')
    expect(JSON.parse(approved.event.content).operation.binding.uploadReceiptId).toBeNull()
  })
})
