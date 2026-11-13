import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
const rpc = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: rpc }))
import { supportsRentalPlaybackOrigin, useRentalPurchaseBridge } from '../useRentalPurchaseBridge'
import { finalizeEvent } from 'nostr-tools'
const terms = { nodeDid: 'did:key:fixture', contentId: 'registered_fixture', sha256: 'a'.repeat(64), priceSats: 8, viewingSeconds: 3600, paymentMethods: ['cashu', 'lightning'] }
const signedEvent = finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(terms)]]},new Uint8Array(32).fill(7))
const offer = { title: 'Film', terms, signedEvent, eventId: signedEvent.id, producer: signedEvent.pubkey }
const installed = { appId: 'indeedhub', appOrigins: ['https://node.test:7778'] }
const quote = { state: 'confirmation_required', network: 'mainnet', mint_url: 'https://original-mint.example.test', operation_id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', envelope_sha256: 'b'.repeat(64), wallet_debit_sats: 10, gross_token_sats: 9, seller_net_sats: 8, expires_at: Math.floor(Date.now() / 1000) + 3600, seller_onion: 'fixture.onion' }
const disposeFixtures: Array<() => void> = []
function fixture(consentBusy: () => boolean = () => false) {
 const child = { postMessage: vi.fn() }
 const bridge = useRentalPurchaseBridge({ consentBusy, appId: () => 'indeedhub', appUrl: () => 'https://node.test:7778/browse', frameWindow: () => child as unknown as Window })
 disposeFixtures.push(() => bridge.dispose())
 const send = (origin = 'https://node.test:7778', source: unknown = child) => bridge.handle({ data: { type: 'archipelago-rental-request', playbackProtocol: 2, id: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', offer }, origin, source } as MessageEvent)
 return { bridge, child, send }
}
afterEach(() => { disposeFixtures.splice(0).forEach(dispose => dispose()); vi.unstubAllGlobals(); vi.useRealTimers(); vi.restoreAllMocks() })
beforeEach(() => { HTMLDialogElement.prototype.showModal = vi.fn() })
beforeEach(() => { vi.stubGlobal('location', new URL('https://node.test')); vi.clearAllMocks(); rpc.call.mockImplementation(async ({ method }) => method === 'media.registration.context' ? installed : method === 'content.native-rental-checkout' ? quote : { handle: 'd'.repeat(64), expires_at: null }) })
describe('native rental confirmation', () => {
 it('switches displayed external Lightning and on-chain requests without polling, cancelling, or node spending',async()=>{
  const externalTerms={...terms,priceSats:546,paymentMethods:['lightning','onchain']}
  const event=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(externalTerms)]]},new Uint8Array(32).fill(7))
  const externalOffer={title:'Film',terms:externalTerms,signedEvent:event,eventId:event.id,producer:event.pubkey}
  const lightningId='11111111-1111-4111-8111-111111111111',onchainId='22222222-2222-4222-8222-222222222222'
  rpc.call.mockImplementation(async({method,params})=>method==='media.registration.context'?installed:method==='content.native-rental-checkout'
    ? params.payment_method==='external-lightning'
      ? {state:'external_payment_required',payment_origin:'external',rail:'lightning',operation_id:lightningId,invoice:'lnbcfixture',price_sats:546,network:'mainnet'}
      : {state:'external_payment_required',payment_origin:'external',rail:'onchain',operation_id:onchainId,address:'bc1qexampleaddress000000000000000000',price_sats:546,network:'mainnet'}
    : {handle:'d'.repeat(64),expires_at:null})
  const f=fixture()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer:externalOffer,paymentMethod:'external-lightning'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.review()
  expect(f.bridge.quote.value?.operation_id).toBe(lightningId)
  f.bridge.changeExternalMethod()
  expect(f.bridge.phase.value).toBe('review')
  f.bridge.selectMethod('external-onchain');await f.bridge.review()
  expect(f.bridge.quote.value?.operation_id).toBe(onchainId)
  f.bridge.changeExternalMethod();f.bridge.selectMethod('external-lightning');await f.bridge.review()
  expect(f.bridge.quote.value?.operation_id).toBe(lightningId)
  const checkout=rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-checkout').map(([call])=>call.params)
  expect(checkout.map(v=>v.payment_method)).toEqual(['external-lightning','external-onchain','external-lightning'])
  expect(checkout.every(v=>v.consent===undefined && v.max_wallet_debit===Number.MAX_SAFE_INTEGER)).toBe(true)
  expect(rpc.call.mock.calls.some(([call])=>['content.native-rental-inspect','content.cancel-purchase','content.invoice-attempt','content.onchain-attempt','lnd.payinvoice'].includes(call.method))).toBe(false)
  expect(f.child.postMessage.mock.calls.some(([message])=>message.result?.handle)).toBe(false)
 })
 it('does not check an external receive request before the customer says payment was sent, and stops on Close',async()=>{
  vi.useFakeTimers()
  const externalTerms={...terms,priceSats:600,paymentMethods:['lightning','onchain']}
  const event=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(externalTerms)]]},new Uint8Array(32).fill(7))
  const externalOffer={title:'Film',terms:externalTerms,signedEvent:event,eventId:event.id,producer:event.pubkey}
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:
    {state:'external_payment_required',payment_origin:'external',rail:'lightning',operation_id:'11111111-1111-4111-8111-111111111111',invoice:'lnbcfixture',price_sats:600,network:'mainnet'})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer:externalOffer,paymentMethod:'external-lightning'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.review()
  const checkout=()=>rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-checkout')
  expect(checkout()).toHaveLength(1)
  await vi.advanceTimersByTimeAsync(10000)
  expect(checkout()).toHaveLength(1)
  f.bridge.changeExternalMethod()
  f.bridge.selectMethod('external-onchain')
  expect(f.bridge.paymentMethod.value).toBe('external-onchain')
  expect(rpc.call.mock.calls.some(([call])=>call.method==='content.cancel-purchase'||call.params?.consent)).toBe(false)
  f.bridge.cancel()
  expect(f.child.postMessage.mock.lastCall?.[0]?.error).toBe('Rental confirmation closed. No new payment was approved.')
  await vi.advanceTimersByTimeAsync(10000)
  expect(checkout()).toHaveLength(1)
 })
 it('does not start another check after Close on an unpaid external quote',async()=>{
  vi.useFakeTimers()
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:
    {state:'external_payment_required',payment_origin:'external',rail:'lightning',operation_id:'11111111-1111-4111-8111-111111111111',invoice:'lnbcfixture',price_sats:8,network:'mainnet'})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,paymentMethod:'external-lightning'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.review()
  const checkout=()=>rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-checkout')
  expect(checkout()).toHaveLength(1)
  await vi.advanceTimersByTimeAsync(10000)
  expect(checkout()).toHaveLength(1)
  f.bridge.cancel()
  expect(f.child.postMessage.mock.lastCall?.[0]?.error).toBe('Rental confirmation closed. No new payment was approved.')
  await vi.advanceTimersByTimeAsync(10000)
  expect(checkout()).toHaveLength(1)
 })
 it('keeps the original external quote and Change action after an explicit check loses connection',async()=>{
  vi.useFakeTimers()
  const externalTerms={...terms,priceSats:600,paymentMethods:['lightning','onchain']}
  const event=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(externalTerms)]]},new Uint8Array(32).fill(7))
  const externalOffer={title:'Film',terms:externalTerms,signedEvent:event,eventId:event.id,producer:event.pubkey}
  let count=0
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:
    ++count===1?{state:'external_payment_required',payment_origin:'external',rail:'lightning',operation_id:'11111111-1111-4111-8111-111111111111',invoice:'lnbcfixture',price_sats:600,network:'mainnet'}:Promise.reject(new Error('private transport detail')))
  const f=fixture()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer:externalOffer,paymentMethod:'external-lightning'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.review()
  f.bridge.checkExternalPayment()
  await vi.advanceTimersByTimeAsync(0)
  expect(f.bridge.phase.value).toBe('external')
  expect(f.bridge.quote.value?.operation_id).toBe('11111111-1111-4111-8111-111111111111')
  expect(f.bridge.error.value).toContain('You can check again, change method')
  expect(f.bridge.error.value).not.toContain('private transport')
  f.bridge.changeExternalMethod()
  expect(f.bridge.phase.value).toBe('review')
  expect(f.bridge.externalCheckRequested.value).toBe(false)
  expect(rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-checkout')).toHaveLength(2)
 })
 it('opens only the exact saved external operation after inspected recovery and locks other rails',async()=>{
  const externalTerms={...terms,priceSats:546,paymentMethods:['lightning','onchain']}
  const event=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(externalTerms)]]},new Uint8Array(32).fill(7))
  const externalOffer={title:'Film',terms:externalTerms,signedEvent:event,eventId:event.id,producer:event.pubkey}
  const f=fixture()
  const originalId='11111111-1111-4111-8111-111111111111'
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.native-rental-inspect'
    ? {state:'recovery',operation_id:originalId,payment_method:'lightning',payment_origin:'external',fee_limit_sats:0}
    : method==='content.native-rental-saved-payment'
      ? {state:'external_payment_required',payment_origin:'external',rail:'lightning',operation_id:originalId,invoice:'lnbcfixture',price_sats:546,network:'mainnet',expires_at:null}
      : Promise.reject(new Error('Unexpected payment RPC')))
  const send=(action:string|undefined,method:string)=>f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action,offer:externalOffer,paymentMethod:method},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await send('inspect','external-lightning')
  await send(undefined,'external-onchain')
  expect(f.child.postMessage.mock.lastCall?.[0]?.error).toContain('different wallet')
  await send(undefined,'external-lightning')
  expect(f.bridge.paymentMethod.value).toBe('external-lightning')
  expect(f.bridge.request.value).toEqual(externalOffer)
  expect(f.bridge.quote.value).toMatchObject({operation_id:originalId,saved_original:true,invoice:'lnbcfixture'})
  expect(f.bridge.phase.value).toBe('external')
  await f.bridge.review();await f.bridge.approve();await f.bridge.checkExternalPayment()
  f.bridge.changeExternalMethod();await f.bridge.cancelUnpaid()
  expect(f.bridge.quote.value?.operation_id).toBe(originalId)
  expect(f.bridge.phase.value).toBe('external')
  expect(rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-saved-payment')).toHaveLength(1)
  expect(rpc.call.mock.calls.find(([call])=>call.method==='content.native-rental-saved-payment')?.[0].params).toEqual({publication:externalOffer.signedEvent,operation_id:originalId})
  expect(rpc.call.mock.calls.some(([call])=>['content.native-rental-checkout','content.cancel-purchase','content.invoice-attempt','content.onchain-attempt'].includes(call.method))).toBe(false)
  f.bridge.cancel()
  expect(f.child.postMessage.mock.lastCall?.[0]?.error).toContain('original payment request remains open')
  await send(undefined,'onchain')
  expect(f.child.postMessage.mock.calls.map(([message])=>message.error).filter(Boolean)).toContain('An earlier payment uses a different wallet. Check that payment before choosing another method. No new payment was started.')
  expect(rpc.call.mock.calls.some(([call])=>call.params?.consent)).toBe(false)
 })
 it('rejects a changed saved external operation without exposing a payment request or checkout',async()=>{
  const film=onchainOffer(), originalId='22222222-2222-4222-8222-222222222222'
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.native-rental-inspect'
    ? {state:'recovery',operation_id:originalId,payment_method:'onchain',payment_origin:'external'}
    : method==='content.native-rental-saved-payment'
      ? {state:'external_payment_required',payment_origin:'external',rail:'onchain',operation_id:'33333333-3333-4333-8333-333333333333',address:'bc1qexampleaddress000000000000000000',price_sats:1000,network:'mainnet',expires_at:null}
      : Promise.reject(new Error('Unexpected payment RPC')))
  const send=(action?:string)=>f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action,offer:film,paymentMethod:'external-onchain'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await send('inspect');await send()
  expect(f.bridge.request.value).toBeNull()
  expect(f.bridge.quote.value).toBeNull()
  expect(f.child.postMessage.mock.lastCall?.[0]?.error).toContain('saved payment details changed')
  expect(rpc.call.mock.calls.some(([call])=>call.method==='content.native-rental-checkout')).toBe(false)
 })
 it('opens a signed free film without quote, consent, or wallet call',async()=>{
  const f=fixture()
  const freeTerms={...terms,contentId:'registered_aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',priceSats:0}
  const freeEvent=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(freeTerms)]]},new Uint8Array(32).fill(7))
  const freeOffer={title:'Film',terms:freeTerms,signedEvent:freeEvent,eventId:freeEvent.id,producer:freeEvent.pubkey}
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{handle:'d'.repeat(64),expires_at:null,playback_url:'/api/rental-playback/'+'d'.repeat(64)})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer:freeOffer,paymentMethod:'free'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call.mock.calls.map(([v])=>v.method)).toEqual(['media.registration.context','content.free-playback-handle'])
  expect(f.child.postMessage.mock.lastCall![0].result).toMatchObject({playbackProtocol:2,handle:'d'.repeat(64),expires_at:null,playback_url:'https://node.test/api/rental-playback/'+'d'.repeat(64)})
  expect(f.bridge.request.value).toBeNull();expect(f.bridge.quote.value).toBeNull()
  rpc.call.mockClear()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,paymentMethod:'free'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call).not.toHaveBeenCalled()
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('requires a payment method')
 })
 it('binds rental calls to one local app scope and aborts it on close', async () => {
  const f=fixture(), other=fixture()
  expect(f.bridge.authorizationScope).not.toBe(other.bridge.authorizationScope)
  await f.send();await f.bridge.review()
  const first=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')[0]![0]
  expect(first.authorizationScope).toBe(f.bridge.authorizationScope)
  expect(first.signal.aborted).toBe(false)
  expect(first.params.authorizationScope).toBeUndefined()
  f.bridge.cancel();expect(first.signal.aborted).toBe(true)
  await f.send();await f.bridge.review()
  const calls=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')
  const next=calls[calls.length-1]![0]
  expect(next.authorizationScope).toBe(f.bridge.authorizationScope)
  expect(next.signal).not.toBe(first.signal);expect(next.signal.aborted).toBe(false)
 })

 it('loads history read-only and strips private provider fields',async()=>{
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{items:[{operation_id:quote.operation_id,publication:signedEvent,rented_at:1100,ended:false,payment_method:'cashu',capability:'private-secret',token:'private-token'}],has_more:false})
  await f.bridge.handle({data:{type:'archipelago-rental-request',id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'history',offset:0,limit:30},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call.mock.calls.map(([v])=>v.method)).toEqual(['media.registration.context','content.native-rental-history'])
  expect(f.child.postMessage.mock.lastCall![0].result.items).toHaveLength(1)
  expect(JSON.stringify(f.child.postMessage.mock.calls)).not.toContain('private-')
  expect(f.bridge.request.value).toBeNull()
 })
 it.each(['active','expired','recovery','owner'])('inspects %s without opening consent or requesting a quote',async state=>{
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state,operation_id:quote.operation_id,started_at:1000,expires_at:4600,capability:'must-not-leak'})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call.mock.calls.map(([v])=>v.method)).toEqual(['media.registration.context','content.native-rental-inspect'])
  expect(f.bridge.request.value).toBeNull();expect(f.bridge.quote.value).toBeNull()
  expect(f.child.postMessage.mock.lastCall![0].result.state).toBe(state)
  expect(JSON.stringify(f.child.postMessage.mock.calls)).not.toContain('must-not-leak')
 })
 it('exposes bounded saved choices and seller-checks the exact selected operation without checkout', async()=>{
  const f=fixture(), oldId='11111111-1111-4111-8111-111111111111', newId='22222222-2222-4222-8222-222222222222'
  rpc.call.mockImplementation(async({method,params})=>method==='media.registration.context'?installed:method==='content.native-rental-inspect'
    ? params.operation_id === newId
      ? {state:'active',operation_id:newId,started_at:null,expires_at:null,payment_method:'cashu',payment_origin:'node',capability:'private'}
      : {state:'multiple_saved_payments',items:[
        {operation_id:oldId,payment_method:'lightning',payment_origin:'node',state:'settled',secret:'private'},
        {operation_id:newId,payment_method:'cashu',payment_origin:'node',state:'settled',secret:'private'},
      ]}
    : Promise.reject(new Error('Unexpected RPC')))
  const send=(operation_id?:string)=>f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer,...(operation_id?{operation_id}:{})},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await send()
  expect(f.child.postMessage.mock.lastCall?.[0]?.result).toMatchObject({state:'multiple_saved_payments',items:[{operation_id:oldId},{operation_id:newId}]})
  expect(JSON.stringify(f.child.postMessage.mock.calls)).not.toContain('private')
  await send(newId)
  expect(rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-inspect').slice(-1)[0]?.[0].params).toEqual({publication:offer.signedEvent,operation_id:newId})
  expect(f.child.postMessage.mock.lastCall?.[0]?.result).toMatchObject({state:'active',operation_id:newId})
  expect(rpc.call.mock.calls.some(([call])=>call.method==='content.native-rental-checkout')).toBe(false)
 })
 it.each(['active-first','expired-first'])('uses the unique seller-verified active on-chain rental after %s candidate inspections', async order=>{
  const f=fixture(), oldId='11111111-1111-4111-8111-111111111111', newId='22222222-2222-4222-8222-222222222222'
  const railTerms={...terms,priceSats:600,paymentMethods:['lightning','onchain']}
  const event=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(railTerms)]]},new Uint8Array(32).fill(7))
  const railOffer={title:'Film',terms:railTerms,signedEvent:event,eventId:event.id,producer:event.pubkey}
  rpc.call.mockImplementation(async({method,params})=>method==='media.registration.context'?installed:
    method==='content.native-rental-inspect'?params.operation_id===newId
      ? {state:'active',operation_id:newId,started_at:null,expires_at:null,payment_method:'onchain',payment_origin:'node',fee_limit_sats:946}
      : params.operation_id===oldId
        ? {state:'expired',operation_id:oldId,started_at:1000,expires_at:4600,payment_method:'lightning',payment_origin:'node',fee_limit_sats:3}
        : {state:'multiple_saved_payments',items:[
          {operation_id:oldId,payment_method:'lightning',payment_origin:'node',state:'settled'},
          {operation_id:newId,payment_method:'onchain',payment_origin:'node',state:'settled'},
        ]}:
    method==='content.native-rental-checkout'?{state:'entitled',operation_id:newId}:
    method==='content.playback-handle'?{handle:'d'.repeat(64),expires_at:null}:
    Promise.reject(new Error('Unexpected RPC')))
  const inspect=(operation_id?:string)=>f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer:railOffer,...(operation_id?{operation_id}:{})},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  const request=()=>f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'dddddddd-dddd-4ddd-8ddd-dddddddddddd',offer:railOffer,paymentMethod:'onchain'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await inspect()
  const ids=order==='active-first'?[newId,oldId]:[oldId,newId]
  await inspect(ids[0]);await request()
  expect(rpc.call.mock.calls.some(([call])=>call.method==='content.native-rental-checkout')).toBe(false)
  await inspect(ids[1]);await request()
  const checkouts=rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-checkout')
  expect(checkouts).toHaveLength(1)
  expect(checkouts[0]![0].params).toMatchObject({payment_method:'onchain',max_wallet_debit:0})
  expect(checkouts[0]![0].params.consent).toBeUndefined()
  expect(f.child.postMessage.mock.lastCall?.[0]?.result).toMatchObject({operation_id:newId,playbackProtocol:2})
 })
 it('requires an explicit exact active choice when two saved rentals are active', async()=>{
  const f=fixture(), first='11111111-1111-4111-8111-111111111111', second='22222222-2222-4222-8222-222222222222'
  rpc.call.mockImplementation(async({method,params})=>method==='media.registration.context'?installed:
    method==='content.native-rental-inspect'?params.operation_id
      ? {state:'active',operation_id:params.operation_id,started_at:null,expires_at:null,payment_method:'cashu',payment_origin:'node'}
      : {state:'multiple_saved_payments',items:[first,second].map(operation_id=>({operation_id,payment_method:'cashu',payment_origin:'node',state:'settled'}))}:
    method==='content.native-rental-checkout'?{state:'entitled',operation_id:second}:
    method==='content.playback-handle'?{handle:'d'.repeat(64),expires_at:null}:
    Promise.reject(new Error('Unexpected RPC')))
  const inspect=(operation_id?:string,select_operation=false)=>f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer,...(operation_id?{operation_id}:{}),...(select_operation?{select_operation:true}:{})},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await inspect();await inspect(first);await inspect(second)
  await f.send()
  expect(rpc.call.mock.calls.some(([call])=>call.method==='content.native-rental-checkout')).toBe(false)
  await inspect('33333333-3333-4333-8333-333333333333',true)
  expect(f.child.postMessage.mock.lastCall?.[0]?.error).toContain('could not be verified')
  expect(rpc.call.mock.calls.some(([call])=>call.method==='content.native-rental-checkout')).toBe(false)
  await inspect(second,true);await f.send()
  expect(rpc.call.mock.calls.filter(([call])=>call.method==='content.native-rental-checkout')).toHaveLength(1)
  expect(f.child.postMessage.mock.lastCall?.[0]?.result?.operation_id).toBe(second)
 })
 it('recovers the original Lightning rail and fee without accepting a changed app choice', async()=>{
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.native-rental-inspect'?{state:'active',operation_id:quote.operation_id,started_at:null,expires_at:null,payment_method:'lightning',fee_limit_sats:3,capability:'private'}:quote)
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(f.child.postMessage.mock.lastCall![0].result.payment_method).toBe('lightning')
  expect(JSON.stringify(f.child.postMessage.mock.calls)).not.toContain('private')
  await f.send()
  expect(f.bridge.paymentMethod.value).toBe('lightning')
  expect(f.bridge.feeLimit.value).toBe('3')
  f.bridge.selectMethod('cashu');f.bridge.setFeeLimit('8')
  expect(f.bridge.paymentMethod.value).toBe('lightning')
  expect(f.bridge.feeLimit.value).toBe('3')
  expect(rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')).toHaveLength(1)
  expect(rpc.call.mock.calls.some(([v])=>v.params?.consent)).toBe(false)
 })
 it('rejects unconfirmed expiry and changed signed terms before any checkout',async()=>{
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'expired',operation_id:quote.operation_id,started_at:null,expires_at:4600})
  const message:any={data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer},origin:'https://node.test:7778',source:f.child}
  await f.bridge.handle(message);expect(f.child.postMessage.mock.lastCall![0].error).toContain('could not be verified')
  rpc.call.mockClear();message.data.offer={...offer,terms:{...terms,priceSats:15}}
  await f.bridge.handle(message);expect(rpc.call).not.toHaveBeenCalled()
 })
 it.each(['recovery','expired'])('never turns an inspected %s history into a fresh checkout',async state=>{
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state,operation_id:quote.operation_id,started_at:1000,expires_at:4600,...(state==='expired'?{payment_method:'cashu',payment_origin:'node'}:{})})
  await f.bridge.handle({data:{type:'archipelago-rental-request',id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  rpc.call.mockClear()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'dddddddd-dddd-4ddd-8ddd-dddddddddddd',offer,paymentMethod:'cashu'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call).not.toHaveBeenCalled()
  expect(f.child.postMessage.mock.lastCall![0].error).toBeTruthy()
  expect(f.bridge.request.value).toBeNull()
 })
 it.each(['lightning','external-cashu','external-lightning'])('never switches %s selection to a retained node Cashu attempt',async paymentMethod=>{
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'recovery',operation_id:quote.operation_id,payment_method:'cashu',payment_origin:'node'})
  await f.bridge.handle({data:{type:'archipelago-rental-request',id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  rpc.call.mockClear()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'dddddddd-dddd-4ddd-8ddd-dddddddddddd',offer,paymentMethod},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call).not.toHaveBeenCalled()
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('different wallet')
  expect(f.bridge.request.value).toBeNull()
  expect(f.bridge.isBusy()).toBe(false)
 })
 it('retains a valid app-selected Lightning method and still requires native fee approval',async()=>{
  const f=fixture()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,paymentMethod:'lightning'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(f.bridge.paymentMethod.value).toBe('lightning')
  expect(f.bridge.feeLimit.value).toBe('')
  expect(rpc.call.mock.calls.some(([v])=>v.method==='content.native-rental-checkout')).toBe(false)
  await f.bridge.review()
  expect(f.bridge.error.value).toContain('maximum Lightning routing fee')
 })
 it('observes an external invoice only after an explicit sent action, without native approval or new preparation',async()=>{
  vi.useFakeTimers()
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'external_payment_required',payment_origin:'external',rail:'lightning',operation_id:quote.operation_id,invoice:'lnbcfixture',price_sats:8,network:'mainnet'})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,paymentMethod:'external-lightning'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.review()
  expect(f.bridge.phase.value).toBe('external')
  expect(f.bridge.quote.value?.invoice).toBe('lnbcfixture')
  const payments=()=>rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')
  expect(payments()).toHaveLength(1)
  expect(payments()[0]![0].params).toMatchObject({payment_method:'external-lightning'})
  expect(payments()[0]![0].params.consent).toBeUndefined()
  await f.bridge.approve();expect(payments()).toHaveLength(1)
  await vi.advanceTimersByTimeAsync(3000);expect(payments()).toHaveLength(1)
  f.bridge.checkExternalPayment()
  await vi.advanceTimersByTimeAsync(0);expect(payments()).toHaveLength(2)
  expect(payments()[1]![0].params.consent).toBeUndefined()
  expect(payments()[1]![0].params.retry_preparation).toBeUndefined()
  f.bridge.cancel();await vi.advanceTimersByTimeAsync(6000);expect(payments()).toHaveLength(2)
 })
 it('rejects unsupported app-selected payment methods before any native quote',async()=>{
  const f=fixture()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,paymentMethod:'onchain'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('not offered')
  expect(rpc.call).not.toHaveBeenCalled()
 })
 it('resumes a paid rental without mounting a native checkout overlay', async()=>{
  const f=fixture()
  let finish!:(value:unknown)=>void
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.native-rental-inspect'?{state:'active',operation_id:quote.operation_id,started_at:null,expires_at:null,payment_method:'cashu'}:method==='content.native-rental-checkout'?new Promise(resolve=>{finish=resolve}):{handle:'d'.repeat(64),expires_at:null})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  const resumed=f.send()
  await vi.waitFor(()=>expect(finish).toBeTypeOf('function'))
  expect(f.bridge.request.value).toBeNull()
  const checkout=rpc.call.mock.calls.find(([v])=>v.method==='content.native-rental-checkout')![0]
  expect(checkout.params.max_wallet_debit).toBe(0)
  expect(checkout.params.renew_expired).toBe(false)
  expect(checkout.params.retry_preparation).toBeUndefined()
  finish({state:'entitled',operation_id:quote.operation_id})
  await resumed
  expect(f.bridge.request.value).toBeNull()
  expect(f.child.postMessage.mock.lastCall![0].result.handle).toBe('d'.repeat(64))
  expect(rpc.call.mock.calls.some(([v])=>v.params?.consent)).toBe(false)
 })
 it('rejects a different operation when reopening an inspected paid rental', async()=>{
  const f=fixture()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.native-rental-inspect'?{state:'active',operation_id:quote.operation_id,started_at:null,expires_at:null,payment_method:'cashu'}:{state:'entitled',operation_id:'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb'})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.send()
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('Original payment operation changed')
  expect(rpc.call.mock.calls.some(([v])=>v.method==='content.playback-handle')).toBe(false)
  expect(rpc.call.mock.calls.some(([v])=>v.params?.consent)).toBe(false)
 })
 it('quotes an explicit Ecash choice without displaying a second wallet selection', async () => {
   const f = fixture()
   await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,paymentMethod:'cashu'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
   expect(f.bridge.paymentMethod.value).toBe('cashu')
   expect(f.bridge.phase.value).toBe('confirm')
   const calls = rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')
   expect(calls).toHaveLength(1)
   expect(calls[0]![0].params.consent).toBeUndefined()
 })
 it('single signed Cashu rail quotes immediately but dispatches consent only once on explicit approval', async () => {
   const f = fixture()
   const singleTerms = {...terms, paymentMethods:['cashu']}
   const event = finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(singleTerms)]]},new Uint8Array(32).fill(7))
   await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer:{...offer,terms:singleTerms,signedEvent:event,eventId:event.id}},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
   expect(f.bridge.phase.value).toBe('confirm')
   expect(rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')).toHaveLength(1)
   expect(rpc.call.mock.calls.find(([v])=>v.method==='content.native-rental-checkout')![0].params.consent).toBeUndefined()
   await Promise.all([f.bridge.approve(), f.bridge.approve()])
   expect(rpc.call.mock.calls.filter(([v])=>v.params?.consent)).toHaveLength(1)
 })
 it('rejects hidden hosts before quoting', async () => {
   vi.spyOn(document, 'visibilityState', 'get').mockReturnValueOnce('hidden')
   const f=fixture(); await f.send()
   expect(f.bridge.request.value).toBeNull()
   expect(f.child.postMessage.mock.lastCall![0].error).toContain('hidden')
   expect(rpc.call.mock.calls.some(([v])=>v.method==='content.native-rental-checkout')).toBe(false)
 })
 it('keeps trusted parent consent contained without requiring a browser top-layer dialog', async () => {
   HTMLDialogElement.prototype.showModal = undefined as any
   const f=fixture();await f.send()
   expect(f.bridge.request.value?.title).toBe('Film')
   expect(f.child.postMessage.mock.calls.some(([message]) => message.error)).toBe(false)
   expect(rpc.call.mock.calls.some(([v])=>v.method==='content.native-rental-checkout')).toBe(false)
 })
 it('requires a Lightning fee budget before quoting and confirms its maximum debit', async () => {
   const f=fixture();await f.send();f.bridge.selectMethod('lightning')
   await f.bridge.review()
   expect(rpc.call.mock.calls.some(([v])=>v.method==='content.native-rental-checkout')).toBe(false)
   f.bridge.setFeeLimit('2')
   rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{...quote,rail:'lightning',network:'mainnet',payee:'02'+'a'.repeat(64),fee_limit_sats:2})
   await f.bridge.review();expect(f.bridge.phase.value).toBe('confirm')
   const options=rpc.call.mock.calls.find(([v])=>v.method==='content.native-rental-checkout')![0]
   expect(options.params.fee_limit_sats).toBe(2);expect(options.params.consent).toBeUndefined()
   expect(f.bridge.quote.value?.wallet_debit_sats).toBe(10)
 })
 it.each([{seller_net_sats:9},{gross_token_sats:7},{wallet_debit_sats:8},{network:'regtest'},{operation_id:'foreign'},{expires_at:0}])('rejects mismatched or malformed native quote %j', async change => {
   const f=fixture(); await f.send()
   rpc.call.mockImplementation(async ({method})=>method==='media.registration.context'?installed:{...quote,...change})
   await f.bridge.review(); expect(f.bridge.quote.value).toBeNull()
   const calls=rpc.call.mock.calls.length; await f.bridge.approve(); expect(rpc.call).toHaveBeenCalledTimes(calls)
 })
 it.each(['producer wallet offline', 'provider endpoint misconfigured', 'seller mint unavailable'])(
  'normalizes native purchase diagnostics without replacing the original quote: %s', async diagnostic => {
   const f = fixture(); await f.send(); await f.bridge.review()
   rpc.call.mockImplementation(async ({ method }) => {
    if (method === 'media.registration.context') return installed
    throw new Error(diagnostic)
   })
   await f.bridge.approve()
   expect(f.bridge.error.value).toBe('The purchase outcome could not be confirmed. Recover the original attempt; do not switch methods or assume payment failed.')
   expect(f.bridge.quote.value?.operation_id).toBe(quote.operation_id)
   expect(f.bridge.phase.value).toBe('review')
   expect(JSON.stringify(f.child.postMessage.mock.calls)).not.toContain(diagnostic)
   const count = rpc.call.mock.calls.length; await f.bridge.approve()
   expect(rpc.call).toHaveBeenCalledTimes(count)
  },
 )
 it.each(['status', 'prepare', 'start'])('does not forward backend diagnostics for playback %s', async action => {
  const f = fixture()
  rpc.call.mockImplementation(async ({ method }) => {
   if (method === 'media.registration.context') return installed
   throw new Error('private seller backend configuration')
  })
  await f.bridge.handle({ data: { type: 'archipelago-rental-request', playbackProtocol: 2,
   id: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', action, handle: 'd'.repeat(64),
   ready_id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa' }, origin: 'https://node.test:7778', source: f.child } as unknown as MessageEvent)
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('Playback could not be verified')
  expect(JSON.stringify(f.child.postMessage.mock.calls)).not.toContain('private seller')
  expect(f.child.postMessage.mock.lastCall![0].result).toBeUndefined()
 })
 it('keeps ambiguous cancellation and its quote while hiding provider diagnostics', async () => {
  const f = fixture(); await f.send(); await f.bridge.review()
  rpc.call.mockImplementation(async ({ method }) => {
   if (method === 'media.registration.context') return installed
   throw new Error('private seller provider error')
  })
  await f.bridge.cancelUnpaid()
  expect(f.bridge.error.value).toContain('Cancellation has not been confirmed')
  expect(f.bridge.error.value).not.toContain('private seller')
  expect(f.bridge.quote.value?.operation_id).toBe(quote.operation_id)
 })

 it('cannot approve a quote without its saved network and mint', async()=>{
  const f=fixture();await f.send()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{...quote,mint_url:undefined})
  await f.bridge.review();expect(f.bridge.quote.value).toBeNull();expect(f.bridge.error.value).toContain('Invalid payment confirmation')
  const calls=rpc.call.mock.calls.length;await f.bridge.approve();expect(rpc.call).toHaveBeenCalledTimes(calls)
 })

 it('ignores foreign frames and origins before RPC', async () => { const f=fixture(); await f.send('https://foreign.test'); await f.send(undefined, {}); expect(rpc.call).not.toHaveBeenCalled() })
 it('requires review then confirmation of the exact debit', async () => {
  const f=fixture(); await f.send(); await f.bridge.approve(); expect(rpc.call).toHaveBeenCalledTimes(1)
  await f.bridge.review(); expect(f.bridge.phase.value).toBe('confirm')
   expect(rpc.call.mock.calls.find(([v]) => v.method==='content.native-rental-checkout')![0].params.consent).toBeUndefined()
   rpc.call.mockImplementation(async ({method})=>method==='media.registration.context'?installed:method==='content.native-rental-checkout'?{state:'entitled',operation_id:quote.operation_id}:{handle:'d'.repeat(64),expires_at:null})
  await f.bridge.approve()
   const calls=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')
   expect(calls[0]![0].params.publication).toEqual(signedEvent)
  expect(calls[1]![0].params.consent).toEqual({operation_id:quote.operation_id,envelope_sha256:quote.envelope_sha256,wallet_debit_sats:10})
  expect(calls[1]![0].params.max_wallet_debit).toBe(10); expect(f.bridge.request.value).toBeNull()
  expect(f.child.postMessage.mock.lastCall![0].result).toEqual({playbackProtocol:2,handle:'d'.repeat(64),expires_at:null,operation_id:quote.operation_id}); expect(rpc.call.mock.calls.some(([v])=>v.method==='content.playback-start')).toBe(false)
 })
  it('forwards an explicit expired-period renewal without changing its reviewed terms', async () => {
   const f=fixture()
   rpc.call.mockImplementation(async ({method}) => method === 'media.registration.context' ? installed : method === 'content.native-rental-inspect' ? {state:'expired'} : quote)
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,renewExpired:true},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.review()
   const call=rpc.call.mock.calls.find(([v])=>v.method==='content.native-rental-checkout')![0]
  expect(call.params.renew_expired).toBe(true)
  expect(call.params.consent).toBeUndefined()
  expect(call.params).toMatchObject({content_id:offer.terms.contentId,expected_price_sats:offer.terms.priceSats,expected_viewing_seconds:offer.terms.viewingSeconds})
 })
 it('allows a new Lightning choice after a settled Cashu viewing period expired', async()=>{
  const f=fixture()
  rpc.call.mockImplementation(async ({method})=>method==='media.registration.context'?installed:
    method==='content.native-rental-inspect'?{state:'expired',operation_id:quote.operation_id,started_at:1000,expires_at:4600,payment_method:'cashu',payment_origin:'node'}:quote)
  await f.bridge.handle({data:{type:'archipelago-rental-request',id:'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(f.child.postMessage.mock.lastCall![0].result.state).toBe('expired')
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,renewExpired:true,paymentMethod:'lightning'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(f.bridge.paymentMethod.value).toBe('lightning')
  expect(f.bridge.selectionLocked.value).toBe(false)
  expect(f.bridge.request.value?.eventId).toBe(offer.eventId)
  expect(rpc.call.mock.calls.some(([v])=>v.method==='content.native-rental-checkout')).toBe(false)
  f.bridge.setFeeLimit('0'); await f.bridge.review()
  const checkout=rpc.call.mock.calls.find(([v])=>v.method==='content.native-rental-checkout')![0]
  expect(checkout.params).toMatchObject({payment_method:'lightning',renew_expired:true,fee_limit_sats:0})
  expect(checkout.params.consent).toBeUndefined()
 })
 it('does not dispatch after closing during installation validation', async()=>{
  const f=fixture(); await f.send(); let release!:(value:unknown)=>void
  rpc.call.mockImplementationOnce(()=>new Promise(resolve=>{release=resolve}))
  const work=f.bridge.review();f.bridge.cancel();release(installed);await work
   expect(rpc.call.mock.calls.some(([v])=>v.method==='content.native-rental-checkout')).toBe(false)
 })
 it('does not assign a delayed payment result to a replacement request', async()=>{
  const f=fixture();await f.send();await f.bridge.review();let release!:(value:unknown)=>void
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:new Promise(resolve=>{release=resolve}))
  const work=f.bridge.approve();await vi.waitFor(()=>expect(release).toBeTypeOf('function'))
  f.bridge.cancel();await f.send();release({state:'entitled',operation_id:quote.operation_id});await work
  expect(f.bridge.phase.value).toBe('review');expect(f.bridge.request.value).toEqual(offer)
  expect(rpc.call.mock.calls.some(([v])=>v.method==='content.playback-handle')).toBe(false)
 })
 it('retries recovery without reusing UI approval after an ambiguous response', async()=>{
  const f=fixture();await f.send();await f.bridge.review()
  rpc.call.mockImplementation(async({method})=>{if(method==='media.registration.context')return installed;throw Error('Response lost')})
  await f.bridge.approve();expect(f.bridge.phase.value).toBe('review');await f.bridge.review()
   expect(rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout').slice(-1)[0]![0].params.consent).toBeUndefined()
 })
 it('clears an unpaid quote only after acknowledged cancellation', async()=>{
  const f=fixture();await f.send();await f.bridge.review()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'unknown'})
  await f.bridge.cancelUnpaid();expect(f.bridge.quote.value?.operation_id).toBe(quote.operation_id)
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'cancelled_unspent'})
  await f.bridge.cancelUnpaid();expect(f.bridge.quote.value).toBeNull()
  expect(rpc.call.mock.calls.filter(([v])=>v.method==='content.cancel-purchase').slice(-1)[0]![0].params).toEqual({onion:'fixture.onion',operation_id:quote.operation_id})
 })
 it('reopens an expired saved Cashu quote without Pay and unlocks methods only after seller-confirmed cancellation', async()=>{
  const expired = {...quote, expires_at: Math.floor(Date.now() / 1000) - 1}
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed
    :method==='content.native-rental-inspect'?{state:'recovery',operation_id:quote.operation_id,payment_method:'cashu',payment_origin:'node'}
    :method==='content.native-rental-checkout'?expired
    :method==='content.cancel-purchase'?{state:'cancelled_unspent',operation_id:quote.operation_id}
    :Promise.reject(new Error('Unexpected payable or status RPC')))
  const f=fixture()
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb',action:'inspect',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.send()
  expect(f.bridge.quote.value).toMatchObject({operation_id:quote.operation_id,expired:true})
  expect(f.bridge.selectionLocked.value).toBe(true)
  f.bridge.approve()
  expect(f.bridge.error.value).toMatch(/expired/)
  expect(rpc.call.mock.calls.some(([call])=>call.params?.consent || ['content.payment-status','content.native-rental-history'].includes(call.method))).toBe(false)
  await f.bridge.cancelUnpaid()
  expect(f.bridge.quote.value).toBeNull()
  expect(f.bridge.selectionLocked.value).toBe(false)
  expect(f.bridge.error.value).toBe('')
  const cancels=rpc.call.mock.calls.filter(([call])=>call.method==='content.cancel-purchase')
  expect(cancels).toHaveLength(1)
  expect(cancels[0]![0].params).toEqual({onion:'fixture.onion',operation_id:quote.operation_id})
  f.bridge.selectMethod('lightning')
  expect(f.bridge.paymentMethod.value).toBe('lightning')
 })
 it('lease status does not open a purchase or confirm spending', async()=>{
  const f=fixture();rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{expires_at:null})
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'status',handle:'d'.repeat(64)},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call.mock.calls.map(([v])=>v.method)).toEqual(['media.registration.context','content.playback-status'])
  expect(f.child.postMessage.mock.lastCall![0].result).toEqual({expires_at:null})
  expect(f.bridge.request.value).toBeNull()
 })

 it('rejects a rental during another native confirmation without contacting the wallet',async()=>{
  const f=fixture(()=>true);await f.send();expect(rpc.call).not.toHaveBeenCalled()
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('other native confirmation')
  expect(f.bridge.request.value).toBeNull()
 })
 it('does not approve a reviewed quote while a signer confirmation owns the surface',async()=>{
  let busy=false;const f=fixture(()=>busy);await f.send();await f.bridge.review()
  const calls=rpc.call.mock.calls.length;busy=true;await f.bridge.approve()
  expect(rpc.call).toHaveBeenCalledTimes(calls);expect(f.bridge.phase.value).toBe('confirm')
  expect(f.bridge.error.value).toContain('other native confirmation')
 })
 it('drops a status response after the surface closes even if its WindowProxy is reused',async()=>{
  const f=fixture();let release!:(value:unknown)=>void
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:new Promise(resolve=>{release=resolve}))
  const work=f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'status',handle:'d'.repeat(64)},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await vi.waitFor(()=>expect(release).toBeTypeOf('function'))
  f.bridge.cancel();release({expires_at:100});await work
  expect(f.child.postMessage).not.toHaveBeenCalled()
 })
 it('does not dispatch when the active frame disappears during installation verification',async()=>{
  const child={postMessage:vi.fn()};let active=true
  const bridge=useRentalPurchaseBridge({appId:()=> 'indeedhub',appUrl:()=> 'https://node.test:7778/browse',frameWindow:()=>active?child as unknown as Window:null})
  await bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer},origin:'https://node.test:7778',source:child} as unknown as MessageEvent)
  let release!:(value:unknown)=>void;rpc.call.mockImplementationOnce(()=>new Promise(resolve=>{release=resolve}))
  const work=bridge.review();active=false;bridge.cancel();release(installed);await work
   expect(rpc.call.mock.calls.some(([v])=>v.method==='content.native-rental-checkout')).toBe(false)
 })

 it('rejects cross-site rental before preparation or spending',async()=>{
  vi.stubGlobal('location',new URL('https://dashboard.onion'))
  const f=fixture();await f.send()
  expect(rpc.call).not.toHaveBeenCalled();expect(f.bridge.request.value).toBeNull()
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('same LAN hostname')
 })
 it('permits same-host ports but rejects separate onions and mixed schemes',()=>{
  expect(supportsRentalPlaybackOrigin('https://node.test:7778','https://node.test')).toBe(true)
  expect(supportsRentalPlaybackOrigin('http://node.test:7778','http://node.test')).toBe(true)
  expect(supportsRentalPlaybackOrigin('http://app.onion','http://dashboard.onion')).toBe(false)
  expect(supportsRentalPlaybackOrigin('http://node.test:7778','https://node.test')).toBe(false)
 })

})

describe('protocol 2 preparation and explicit Start',()=>{
 it('rejects legacy callers before a wallet request',async()=>{
  const f=fixture();await f.bridge.handle({data:{type:'archipelago-rental-request',id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call).not.toHaveBeenCalled();expect(f.child.postMessage.mock.lastCall![0].error).toContain('protocol 2')
 })
 it('closing while preparation waits cancels polling and never approves payment',async()=>{
  vi.useFakeTimers(); const f=fixture();await f.send()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'preparing',completed_bytes:4,total_bytes:16})
  const work=f.bridge.review();await vi.advanceTimersByTimeAsync(0)
  expect(f.bridge.phase.value).toBe('preparing');expect(f.bridge.progress.value).toContain('25%')
  f.bridge.cancel();await work;await vi.advanceTimersByTimeAsync(10000)
   const payments=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout');expect(payments).toHaveLength(1);expect(payments[0]![0].params.consent).toBeUndefined()
 })
 it('preparation reaches confirmation without automatically accepting it',async()=>{
  vi.useFakeTimers();const f=fixture();await f.send();let polls=0
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:++polls===1?{state:'preparing',completed_bytes:0,total_bytes:16}:quote)
  const work=f.bridge.review();await vi.advanceTimersByTimeAsync(2000);await work
   expect(f.bridge.phase.value).toBe('confirm');expect(rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout').every(([v])=>v.params.consent===undefined)).toBe(true)
 })
 it('only a distinct Start action returns the local playback URL',async()=>{
  const f=fixture();const ready='aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa'
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.playback-prepare'?{state:'ready',ready_id:ready,handle:'d'.repeat(64),viewing_seconds:3600,started_at:null,expires_at:null}:{state:'started',started_at:100,expires_at:3700,playback_url:'/api/rental-playback/'+'d'.repeat(64)})
  const event=(action:string)=>({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action,handle:'d'.repeat(64),ready_id:ready},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.handle(event('prepare'));expect(f.child.postMessage.mock.lastCall![0].result.playback_url).toBeUndefined();expect(rpc.call.mock.calls.some(([v])=>v.method==='content.playback-start')).toBe(false)
  await f.bridge.handle(event('start'));expect(f.child.postMessage.mock.lastCall![0].result.playback_url).toBe('https://node.test/api/rental-playback/'+'d'.repeat(64))
  expect(rpc.call.mock.calls.filter(([v])=>v.method==='media.registration.context')).toHaveLength(2)
 })
})

describe('provider request cancellation ownership',()=>{
 it('cancels only the matching native request and cannot approve its old quote',async()=>{
  const f=fixture();await f.send();await f.bridge.review()
  const event=(id:string)=>({data:{type:'archipelago-rental-request',playbackProtocol:2,action:'cancel',id},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await f.bridge.handle(event('bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb'));expect(f.bridge.phase.value).toBe('confirm')
  await f.bridge.handle(event('cccccccc-cccc-4ccc-8ccc-cccccccccccc'));expect(f.bridge.request.value).toBeNull()
  const calls=rpc.call.mock.calls.length;await f.bridge.approve();expect(rpc.call).toHaveBeenCalledTimes(calls)
 })
 it('drops Start after closing during installed-frame verification',async()=>{
  const f=fixture();let release!:(value:unknown)=>void
  rpc.call.mockImplementationOnce(()=>new Promise(resolve=>{release=resolve}))
  const work=f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'start',handle:'d'.repeat(64),ready_id:'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  f.bridge.cancel();release(installed);await work
  expect(rpc.call.mock.calls.some(([v])=>v.method==='content.playback-start')).toBe(false)
 })
})

describe('strict protocol responses and approved-operation recovery',()=>{
 it('rejects unknown actions rather than opening a purchase',async()=>{
  const f=fixture();await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'unexpected',offer},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(rpc.call).not.toHaveBeenCalled();expect(f.bridge.request.value).toBeNull()
 })
 it('observes preparation after one consent with zero debit until the original entitlement is ready',async()=>{
  vi.useFakeTimers();const f=fixture();await f.send();await f.bridge.review();let payments=0
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.playback-handle'?{handle:'d'.repeat(64),expires_at:null}:++payments<3?{state:'preparing',completed_bytes:payments,total_bytes:16}:{state:'entitled',operation_id:quote.operation_id})
  const work=f.bridge.approve();await vi.advanceTimersByTimeAsync(0);expect(f.bridge.phase.value).toBe('preparing');expect(f.bridge.error.value).toBe('')
  await f.bridge.approve();await vi.advanceTimersByTimeAsync(4000);await work
  const calls=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout').slice(1).map(([v])=>v)
  expect(calls).toHaveLength(3);expect(calls.filter(v=>v.params.consent)).toHaveLength(1)
  expect(calls[0]!.params.consent).toEqual({operation_id:quote.operation_id,envelope_sha256:quote.envelope_sha256,wallet_debit_sats:quote.wallet_debit_sats})
  for(const call of calls.slice(1)){expect(call.params).toMatchObject({max_wallet_debit:0,renew_expired:false,publication:signedEvent,payment_method:'cashu',seller_did:terms.nodeDid,content_id:terms.contentId,expected_sha256:terms.sha256,expected_price_sats:8,expected_viewing_seconds:3600});expect(call.params.consent).toBeUndefined();expect(call.params.retry_preparation).toBeUndefined();expect(call.maxRetries).toBe(0)}
  expect(f.child.postMessage.mock.lastCall![0].result.operation_id).toBe(quote.operation_id);expect(f.bridge.request.value).toBeNull()
 })
 it('closing after approval stops observation without claiming no payment or cancelling it',async()=>{
  vi.useFakeTimers();const f=fixture();await f.send();await f.bridge.review()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'preparing',completed_bytes:1,total_bytes:16})
  const work=f.bridge.approve();await vi.advanceTimersByTimeAsync(0);expect(f.bridge.quote.value?.approval_sent).toBe(true)
  await f.bridge.cancelUnpaid();expect(rpc.call.mock.calls.some(([v])=>v.method==='content.cancel-purchase')).toBe(false)
  f.bridge.cancel();await work;await vi.advanceTimersByTimeAsync(6000)
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('Payment may be processing')
  expect(rpc.call.mock.calls.filter(([v])=>v.params?.consent)).toHaveLength(1)
 })
 it('bounds preparation waiting and retains the original approval for zero-debit retry',async()=>{
  vi.useFakeTimers();const f=fixture();await f.send();await f.bridge.review()
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'preparing',completed_bytes:0,total_bytes:16})
  const work=f.bridge.approve();await vi.advanceTimersByTimeAsync(300000);await work
  expect(f.bridge.error.value).toContain('timed out');expect(f.bridge.phase.value).toBe('review');expect(f.bridge.quote.value?.operation_id).toBe(quote.operation_id)
  const calls=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout').slice(1);expect(calls).toHaveLength(150);expect(calls.filter(([v])=>v.params.consent)).toHaveLength(1);expect(calls.slice(1).every(([v])=>v.params.max_wallet_debit===0)).toBe(true)
  const count=rpc.call.mock.calls.length;await f.bridge.approve();expect(rpc.call).toHaveBeenCalledTimes(count)
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.playback-handle'?{handle:'d'.repeat(64),expires_at:null}:{state:'entitled',operation_id:quote.operation_id})
  await f.bridge.review();const retries=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout');const retry=retries[retries.length-1]![0];expect(retry.params.max_wallet_debit).toBe(0);expect(retry.params.consent).toBeUndefined();expect(retry.params.retry_preparation).toBeUndefined()
 })
 it.each(['preparing','entitled'])('refuses a changed original operation during %s',async state=>{
  vi.useFakeTimers();const f=fixture();await f.send();await f.bridge.review();let calls=0
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:++calls===1?{state:'preparing',completed_bytes:0,total_bytes:16}:{state,operation_id:'eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee',completed_bytes:1,total_bytes:16})
  const work=f.bridge.approve();await vi.advanceTimersByTimeAsync(2000);await work
  expect(f.bridge.error.value).toContain('Original payment operation changed');expect(rpc.call.mock.calls.some(([v])=>v.method==='content.playback-handle')).toBe(false)
  expect(rpc.call.mock.calls.filter(([v])=>v.params?.consent)).toHaveLength(1)
 })
 it('never turns post-approval observation into another payable confirmation',async()=>{
  vi.useFakeTimers();const f=fixture();await f.send();await f.bridge.review();let calls=0
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:++calls===1?{state:'preparing',completed_bytes:0,total_bytes:16}:quote)
  const work=f.bridge.approve();await vi.advanceTimersByTimeAsync(2000);await work
  expect(f.bridge.phase.value).toBe('review');expect(f.bridge.error.value).toContain('No further payment');await f.bridge.approve();expect(rpc.call.mock.calls.filter(([v])=>v.params?.consent)).toHaveLength(1)
 })
 it.each([
  {state:'ready',ready_id:'invalid',handle:'d'.repeat(64),viewing_seconds:60,started_at:null,expires_at:null},
  {state:'preparing',completed_bytes:20,total_bytes:10,viewing_seconds:60,started_at:null,expires_at:null},
  {state:'ready',ready_id:'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',handle:'d'.repeat(64),viewing_seconds:0,started_at:null,expires_at:null},
  {state:'expired',started_at:100,expires_at:200,playback_url:'/api/rental-playback/'+'d'.repeat(64)},
 ])('rejects malformed or URL-bearing non-started states',async(result)=>{
  const f=fixture();rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:result)
  await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'prepare',handle:'d'.repeat(64)},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  expect(f.child.postMessage.mock.lastCall![0].error).toContain('Playback state');expect(f.child.postMessage.mock.lastCall![0].result).toBeUndefined()
 })
 it('drops a completed Start response from a closed frame generation',async()=>{
  const f=fixture();let release!:(value:unknown)=>void
  rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:new Promise(resolve=>{release=resolve}))
  const work=f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action:'start',handle:'d'.repeat(64),ready_id:'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
  await vi.waitFor(()=>expect(release).toBeTypeOf('function'));f.bridge.cancel();release({state:'started',started_at:100,expires_at:200,playback_url:'/api/rental-playback/'+'d'.repeat(64)});await work
  expect(f.child.postMessage).not.toHaveBeenCalled()
 })
})

it('rejects a changed original viewing window on a recovered Start',async()=>{
 const f=fixture();const handle='d'.repeat(64),ready='aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa'
 rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:method==='content.playback-prepare'?{state:'ready',ready_id:ready,handle,viewing_seconds:3600,started_at:100,expires_at:3700}:{state:'started',started_at:200,expires_at:3800,playback_url:'/api/rental-playback/'+handle})
 const event=(action:string)=>({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',action,handle,ready_id:ready},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
 await f.bridge.handle(event('prepare'));await f.bridge.handle(event('start'))
 expect(f.child.postMessage.mock.lastCall![0].error).toContain('original viewing window');expect(f.child.postMessage.mock.lastCall![0].result).toBeUndefined()
})

it('accepts an external token only from native review and requires explicit approval of its entire amount',async()=>{
 const f=fixture();let quotes=0
 rpc.call.mockImplementation(async({method,params})=>method==='media.registration.context'?installed:method==='content.playback-handle'?{handle:'d'.repeat(64),expires_at:null}:params.consent?{state:'entitled',operation_id:quote.operation_id}:++quotes===1?{state:'external_token_required',rail:'cashu',payment_origin:'external',network:'mainnet',mint_url:quote.mint_url,seller_net_sats:8}:{...quote,payment_origin:'external',wallet_debit_sats:9,redemption_fee_sats:1})
 await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer,paymentMethod:'external-cashu',external_token:'app-must-not-supply-token'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
 await f.bridge.review()
 expect(f.bridge.phase.value).toBe('review');expect(f.bridge.quote.value?.mint_url).toBe(quote.mint_url)
 const payments=()=>rpc.call.mock.calls.filter(([value])=>value.method==='content.native-rental-checkout')
 expect(payments()[0]![0].params.external_token).toBeUndefined()
 await f.bridge.review('cashuA-native-input')
 expect(f.bridge.phase.value).toBe('confirm')
 expect(payments()[1]![0].params.external_token).toBe('cashuA-native-input')
 expect(payments().every(([value])=>!value.params.consent)).toBe(true)
 await f.bridge.approve()
 expect(payments()[2]![0].params).toMatchObject({payment_method:'external-cashu',consent:{operation_id:quote.operation_id,wallet_debit_sats:9}})
 expect(payments()[2]![0].params.external_token).toBeUndefined()
 expect(JSON.stringify(f.child.postMessage.mock.calls)).not.toContain('cashuA-native-input')
})

function onchainOffer() {
 const t={...terms,priceSats:1000,paymentMethods:['onchain']}
 const event=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(t)]]},new Uint8Array(32).fill(7))
 return {...offer,terms:t,signedEvent:event,eventId:event.id}
}
it('requires exact on-chain network fees before dispatch and recovers pending confirmation without another approval',async()=>{
 const f=fixture();const film=onchainOffer()
 await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer:film,paymentMethod:'onchain'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
 await f.bridge.review();expect(f.bridge.error.value).toContain('maximum network fee')
 f.bridge.setFeeLimit('100')
 let sent=false
 rpc.call.mockImplementation(async({method,params})=>method==='media.registration.context'?installed:sent||params.consent?(sent=true,{state:'onchain_pending',rail:'onchain',operation_id:quote.operation_id,network:'regtest',price_sats:1000}):{...quote,rail:'onchain',network:'regtest',fee_limit_sats:100,network_fee_sats:60,wallet_debit_sats:1060,gross_token_sats:1000,seller_net_sats:1000,expires_at:null})
 await f.bridge.review();expect(f.bridge.phase.value).toBe('confirm')
 await f.bridge.approve();expect(f.bridge.phase.value).toBe('external')
 await f.bridge.review();expect(f.bridge.phase.value).toBe('external')
 const calls=rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')
 expect(calls.filter(([v])=>v.params.consent)).toHaveLength(1)
 expect(calls[1]![0].params.consent.wallet_debit_sats).toBe(1060)
})
it('external Bitcoin exposes only the original address and never requests a node fee or debit',async()=>{
 const f=fixture();const film=onchainOffer()
 rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?installed:{state:'external_payment_required',payment_origin:'external',rail:'onchain',operation_id:quote.operation_id,address:'bcrt1q'+'a'.repeat(38),price_sats:1000,network:'regtest'})
 await f.bridge.handle({data:{type:'archipelago-rental-request',playbackProtocol:2,id:'cccccccc-cccc-4ccc-8ccc-cccccccccccc',offer:film,paymentMethod:'external-onchain'},origin:'https://node.test:7778',source:f.child} as unknown as MessageEvent)
 await f.bridge.review();expect(f.bridge.phase.value).toBe('external')
 await f.bridge.review()
 for(const [call] of rpc.call.mock.calls.filter(([v])=>v.method==='content.native-rental-checkout')) {
  expect(call.params.fee_limit_sats).toBeUndefined();expect(call.params.consent).toBeUndefined()
 }
})
