import { mount, flushPromises } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AIConnectionModal from '../AIConnectionModal.vue'
import AISetupTopUp from '../AISetupTopUp.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client',()=>({rpcClient:{call:vi.fn()}}))
vi.mock('@/composables/useModalHistory',()=>({useModalHistory:vi.fn()}))
vi.mock('../AISetupTopUp.vue',()=>({default:{props:['active'],template:'<div />'}}))
const state=()=>({schema:1,settings:{provider:'routstr',openai_model:''},claude_configured:false,openai_configured:false,local_ready:false,routstr_remaining_sats:100})
const wrappers:ReturnType<typeof mount>[]=[]
async function modal(){const w=mount(AIConnectionModal,{props:{show:false},global:{stubs:{BaseModal:{props:['show'],template:'<div v-if="show"><slot/><slot name="footer"/></div>'}}}});wrappers.push(w);await w.setProps({show:true});await flushPromises();return w}
function button(w:ReturnType<typeof mount>,label:string){return w.findAll('button').find(b=>b.text()===label)!}
const writes=()=>vi.mocked(rpcClient.call).mock.calls.map(([r])=>r).filter(r=>['system.settings.set','assistant.budget-set'].includes(r.method))
beforeEach(()=>{vi.clearAllMocks();vi.mocked(rpcClient.call).mockImplementation(async({method})=>method==='system.settings.get'?{value:state()}:method==='assistant.budget-get'?{allowance_sats:100,spent_sats:0,remaining_sats:100}:{balance_sats:0})})
afterEach(()=>wrappers.splice(0).forEach(w=>w.unmount()))
describe('inline funding',()=>{
 it('refreshes after receipt without advancing or authorizing',async()=>{const w=await modal();vi.mocked(rpcClient.call).mockResolvedValueOnce({balance_sats:250});w.findComponent(AISetupTopUp).vm.$emit('received');await flushPromises();expect(w.text()).toContain('250 sats');expect(w.text()).toContain('Step 1 of 3');expect(writes()).toHaveLength(0);expect(w.emitted('configured')).toBeUndefined()})
 it('distinguishes unknown balance from zero',async()=>{const w=await modal();vi.mocked(rpcClient.call).mockRejectedValueOnce(new Error('offline'));await button(w,'Next').trigger('click');await flushPromises();expect(w.text()).toContain('Could not check the ecash balance');expect(w.text()).not.toContain('Add ecash to this node before continuing.');expect(writes()).toHaveLength(0)})
 it('ignores a stale balance response after a new receipt',async()=>{const w=await modal();let resolve!:(v:unknown)=>void;vi.mocked(rpcClient.call).mockImplementationOnce(()=>new Promise(r=>{resolve=r}));w.findComponent(AISetupTopUp).vm.$emit('received');await flushPromises();vi.mocked(rpcClient.call).mockResolvedValueOnce({balance_sats:250});w.findComponent(AISetupTopUp).vm.$emit('received');await flushPromises();resolve({balance_sats:0});await flushPromises();expect(w.text()).toContain('250 sats');expect(writes()).toHaveLength(0)})
})
