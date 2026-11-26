import { mount, flushPromises } from '@vue/test-utils'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import PaymentSuccessPane from '../PaymentSuccessPane.vue'
import AISetupTopUp from '../AISetupTopUp.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client',()=>({rpcClient:{call:vi.fn()}}))
vi.mock('vue-i18n',()=>({useI18n:()=>({t:(key:string)=>key==='common.done'?'Done':key})}))
vi.mock('../ScreensaverRing.vue',()=>({default:{template:'<div />'}}))
vi.mock('qrcode',()=>({toCanvas:vi.fn()}))
vi.mock('../CopyButton.vue',()=>({default:{props:['value'],template:'<button>Copy</button>'}}))
const wrappers:ReturnType<typeof mount>[]=[]
function modal(){const w=mount(AISetupTopUp,{props:{active:true}});wrappers.push(w);return w}
async function start(w:ReturnType<typeof mount>){await w.get('button').trigger('click');await flushPromises()}
beforeEach(()=>{vi.useFakeTimers();vi.clearAllMocks();vi.mocked(rpcClient.call).mockImplementation(async({method})=>method==='wallet.ecash-lnaddress'?{address:'preview@node.invalid'}:{received_sats:0})})
afterEach(()=>{wrappers.splice(0).forEach(w=>w.unmount());vi.useRealTimers()})
it('waits for an explicit top-up action and never opens another modal or sends funds',async()=>{
 const w=modal();expect(rpcClient.call).not.toHaveBeenCalled();await start(w)
 expect(w.text()).toContain('preview@node.invalid');expect(w.text()).toContain('Waiting for your payment')
 expect(vi.mocked(rpcClient.call).mock.calls.map(([r])=>r.method)).toEqual(['wallet.ecash-lnaddress','wallet.ecash-lnaddress-claim'])
})
it('reports pending recovery, then confirms a claimed payment once and stops polling',async()=>{
 const w=modal();await start(w);vi.mocked(rpcClient.call).mockResolvedValueOnce({received_sats:0,failed_count:1})
 await vi.advanceTimersByTimeAsync(3000);await flushPromises();expect(w.text()).toContain('Finishing the ecash claim')
 vi.mocked(rpcClient.call).mockResolvedValueOnce({received_sats:1000})
 await vi.advanceTimersByTimeAsync(3000);await flushPromises();expect(w.emitted('received')).toHaveLength(1)
 expect(w.findComponent(PaymentSuccessPane).props('amount')).toBe(1000);expect(w.text()).toContain('RECEIVED')
 await w.findAll('button').find(b=>b.text()==='Done')!.trigger('click');expect(w.emitted('continue')).toHaveLength(1)
 const count=vi.mocked(rpcClient.call).mock.calls.length;await vi.advanceTimersByTimeAsync(15000);expect(rpcClient.call).toHaveBeenCalledTimes(count)
})
it('does not replay an old durable receipt as a new payment',async()=>{
 const w=modal();await start(w);vi.mocked(rpcClient.call).mockResolvedValueOnce({received_sats:0,receipt_id:123,receipt_sats:1000,receipt_at:Math.floor(Date.now()/1000)-500})
 await vi.advanceTimersByTimeAsync(3000);await flushPromises();expect(w.emitted('received')).toBeUndefined()
})
it('ignores a receipt arriving after close and does not overlap claim calls',async()=>{
 let resolve!:(value:unknown)=>void;vi.mocked(rpcClient.call).mockImplementation(async({method})=>method==='wallet.ecash-lnaddress'?{address:'preview@node.invalid'}:new Promise(r=>{resolve=r}))
 const w=modal();await start(w);await vi.advanceTimersByTimeAsync(12000);expect(rpcClient.call).toHaveBeenCalledTimes(2)
 await w.setProps({active:false});resolve({received_sats:1000});await flushPromises();await vi.advanceTimersByTimeAsync(12000)
 expect(w.emitted('received')).toBeUndefined();expect(rpcClient.call).toHaveBeenCalledTimes(2)
})
it('keeps a retryable outage distinct from an unpaid invoice',async()=>{
 const w=modal();await start(w);vi.mocked(rpcClient.call).mockRejectedValueOnce(new Error('offline'))
 await vi.advanceTimersByTimeAsync(3000);await flushPromises();expect(w.text()).toContain('do not pay again if you already paid');expect(w.emitted('received')).toBeUndefined()
})
it('prepares the QR automatically when requested without sending funds', async()=>{
 const w=mount(AISetupTopUp,{props:{active:true,autoStart:true}});wrappers.push(w);await flushPromises()
 expect(w.text()).toContain('preview@node.invalid')
 expect(vi.mocked(rpcClient.call).mock.calls.map(([r])=>r.method)).toEqual(['wallet.ecash-lnaddress','wallet.ecash-lnaddress-claim'])
})
