import { afterEach, expect, it, vi } from 'vitest'
import { defineComponent } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { useFleetData } from '../useFleetData'
import Fleet from '../../Fleet.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('vue-router', () => ({ RouterLink: { template: '<a><slot /></a>' }, useRouter: () => ({ push: vi.fn() }) }))
const sample = { timestamp: '2026-10-25T12:00:00Z', cpu_pct: 12, mem_pct: 23, disk_pct: 34 }
const newer = { ...sample, cpu_pct: 45 }
const mounted: ReturnType<typeof mount>[] = []
afterEach(() => { mounted.splice(0).forEach(w => w.unmount()); sessionStorage.clear(); vi.resetAllMocks() })
function deferred() { let resolve!: (v: any) => void; let reject!: (v: any) => void; const promise = new Promise((a,b) => { resolve=a;reject=b }); return {resolve,reject,promise} }
function transport(history: (id: string) => any) {
 vi.mocked(rpcClient.call).mockImplementation(({method, params}: any) => method === 'telemetry.fleet-node-history' ? history(params.node_id) : Promise.resolve({nodes:[{node_id:'A'},{node_id:'B'}],alerts:[]}) as never)
}
async function harness() { let state!: ReturnType<typeof useFleetData>; const w = mount(defineComponent({setup(){state=useFleetData();return ()=>null}})); mounted.push(w); await flushPromises(); state.selectNode('A'); await flushPromises(); return state }
it.each(['resolve','reject'] as const)('ignores old node %s after switch while Refresh is pending', async outcome => {
 let first=true; const a=deferred(); const b=deferred(); transport(id => id==='B' ? b.promise : first ? (first=false,Promise.resolve({entries:[sample]})) : a.promise)
 const s=await harness(); const refresh=s.refreshAll(); await flushPromises(); expect(s.refreshing.value).toBe(true)
 s.selectNode('B'); await flushPromises(); expect(s.nodeHistory.value).toEqual([]); expect(s.nodeHistoryLoading.value).toBe(true)
 a[outcome](outcome==='resolve'?{entries:[sample]}:new Error('old failure')); await refresh; await flushPromises()
 expect(s.nodeHistory.value).toEqual([]); expect(s.nodeHistoryMessage.value).toBe(''); expect(s.nodeHistoryLoading.value).toBe(true)
 b.resolve({entries:[newer]}); await flushPromises(); expect(s.nodeHistory.value).toEqual([newer]); expect(s.nodeHistoryLoading.value).toBe(false)
})
it.each(['old-failure','old-success'])('latest refresh owns state across %s overlap', async order => {
 let n=0; const old=deferred(); const fresh=deferred(); transport(()=>++n===1?Promise.resolve({entries:[sample]}):n===2?old.promise:fresh.promise)
 const s=await harness(); const r1=s.refreshAll(); const r2=s.refreshAll(); await flushPromises()
 if(order==='old-failure') {fresh.resolve({entries:[newer]});await r2;old.reject(new Error('old'));await r1;expect(s.nodeHistory.value).toEqual([newer]);expect(s.nodeHistoryMessage.value).toBe('')}
 else {fresh.reject(new Error('new'));await r2;old.resolve({entries:[newer]});await r1;expect(s.nodeHistory.value).toEqual([sample]);expect(s.nodeHistoryMessage.value).toContain('last received history')}
 expect(s.refreshing.value).toBe(false);expect(s.nodeHistoryLoading.value).toBe(false)
})
it('explicit unavailable overrides supplied legacy and current arrays',async()=>{let response:any={entries:[sample]};transport(()=>Promise.resolve(response));const s=await harness();response={history_available:false,history:[sample],entries:[newer]};await s.refreshAll();expect(s.nodeHistory.value).toEqual([]);expect(s.nodeHistoryMessage.value).toContain('unavailable')})
it.each([null, {entries:[null]}, {entries:'invalid'}])('malformed payload %j retains history and failure label',async bad=>{let response:any={entries:[sample]};transport(()=>Promise.resolve(response));const s=await harness();response=bad;await s.refreshAll();expect(s.nodeHistory.value).toEqual([sample]);expect(s.nodeHistoryMessage.value).toContain('last received history')})
it.each([
 { ...sample, timestamp: '' },
 { ...sample, timestamp: 'invalid-date' },
 { timestamp: sample.timestamp },
 { ...sample, cpu_pct: null },
 { ...sample, cpu_pct: 'not-a-number' },
 { ...sample, cpu_pct: 101 },
])('rejects malformed history row %j instead of replacing good history',async bad=>{let response:any={entries:[sample]};transport(()=>Promise.resolve(response));const s=await harness();response={entries:[bad]};await s.refreshAll();expect(s.nodeHistory.value).toEqual([sample]);expect(s.nodeHistoryMessage.value).toContain('last received history')})
it('mounted view retains warning when status succeeds but selected history fails',async()=>{let fail=false;transport(()=>fail?Promise.reject(new Error('offline')):Promise.resolve({entries:[sample]}));const w=mount(Fleet,{global:{stubs:{BackButton:true,LineChart:true}}});mounted.push(w);await flushPromises();await w.findAll('.fleet-node-card')[0]!.trigger('click');await flushPromises();fail=true;await w.findAll('button').find(b=>b.text()==='Refresh')!.trigger('click');await flushPromises();expect(w.text()).toContain('History refresh failed. Showing the last received history.');expect(w.text()).toContain('CPU History');expect(w.text()).not.toContain('Fleet refresh failed.')})
