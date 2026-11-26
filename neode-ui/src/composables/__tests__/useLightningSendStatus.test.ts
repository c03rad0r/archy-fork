import { mount, flushPromises } from '@vue/test-utils'
import { ref } from 'vue'
import { beforeEach, afterEach, expect, it, vi } from 'vitest'
import { useLightningSendStatus } from '../useLightningSendStatus'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
const wrappers: ReturnType<typeof mount>[] = []
const reply = (channels: unknown[] = [], total_outbound = 0) => ({ channels, total_outbound })
const funded = () => reply([{ active: true, status: 'active', local_balance: 1000 }], 1000)
function open() {
 const active = ref(true)
 let state!: ReturnType<typeof useLightningSendStatus>
 const wrapper=mount({setup(){ state=useLightningSendStatus(active); return ()=>null }});wrappers.push(wrapper)
 return {active, get state(){return state}}
}
beforeEach(()=>{vi.useFakeTimers();vi.clearAllMocks();vi.mocked(rpcClient.call).mockResolvedValue(reply())})
afterEach(()=>{wrappers.splice(0).forEach(w=>w.unmount());vi.useRealTimers()})
it('unlocks an existing funded active channel on the first successful read',async()=>{
 vi.mocked(rpcClient.call).mockResolvedValue(funded());const {state}=open();await flushPromises();expect(state.ready.value).toBe(true)
})
it('automatically moves from no channel through pending to ready',async()=>{
 const {state}=open();await flushPromises();expect(state.ready.value).toBe(false)
 vi.mocked(rpcClient.call).mockResolvedValue(reply([{active:false,status:'pending_open',local_balance:1000}],0))
 await vi.advanceTimersByTimeAsync(5000);expect(state.message.value).toContain('confirmations');expect(state.ready.value).toBe(false)
 vi.mocked(rpcClient.call).mockResolvedValue(funded());await vi.advanceTimersByTimeAsync(5000);expect(state.ready.value).toBe(true)
})
it('does not mistake an inactive balance or empty inbound channel for send readiness',async()=>{
 vi.mocked(rpcClient.call).mockResolvedValue(reply([{active:false,status:'inactive',local_balance:1000},{active:true,status:'active',local_balance:0}],1000))
 const {state}=open();await flushPromises();expect(state.ready.value).toBe(false);expect(state.message.value).toContain('no outbound balance')
})
it('retains verified readiness through a transient failure, then follows newer valid state',async()=>{
 vi.mocked(rpcClient.call).mockResolvedValue(funded());const {state}=open();await flushPromises()
 vi.mocked(rpcClient.call).mockRejectedValue(new Error('offline'));await vi.advanceTimersByTimeAsync(5000)
 expect(state.ready.value).toBe(true);expect(state.message.value).toContain('last verified state')
 vi.mocked(rpcClient.call).mockResolvedValue(reply());await vi.advanceTimersByTimeAsync(5000);expect(state.ready.value).toBe(false)
})
it('does not call an unavailable endpoint proof that another channel is needed',async()=>{
 vi.mocked(rpcClient.call).mockRejectedValue(new Error('offline'));const {state}=open();await flushPromises()
 expect(state.message.value).toContain('does not mean you need another channel')
 vi.mocked(rpcClient.call).mockResolvedValue(funded());await state.refresh();expect(state.ready.value).toBe(true)
})
it('ignores stale replies after closing and stops background polling',async()=>{
 let resolve!:(r:unknown)=>void;vi.mocked(rpcClient.call).mockImplementationOnce(()=>new Promise(r=>resolve=r))
 const {state,active}=open();active.value=false;await flushPromises();resolve(funded());await flushPromises()
 expect(state.ready.value).toBe(false);await vi.advanceTimersByTimeAsync(20000);expect(rpcClient.call).toHaveBeenCalledTimes(1)
 vi.mocked(rpcClient.call).mockResolvedValue(funded());active.value=true;await flushPromises();expect(state.ready.value).toBe(true)
})
