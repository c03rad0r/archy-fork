import { mount, flushPromises } from '@vue/test-utils'
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest'
import AIConnectionModal from '../AIConnectionModal.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('@/composables/useModalHistory', () => ({ useModalHistory: vi.fn() }))
vi.mock('../AISetupTopUp.vue', () => ({ default: { props: ['active'], template: '<div data-testid="inline-top-up" />' } }))
let balance=250, allowance=0, claude=false, openai=false
const state=()=>({schema:1,settings:{provider:'auto',openai_model:'',routstr_peer:'saved-peer'},claude_configured:claude,openai_configured:openai,local_ready:false,routstr_remaining_sats:allowance})
const wrappers:ReturnType<typeof mount>[]=[]
async function modal(){const w=mount(AIConnectionModal,{props:{show:false},global:{stubs:{BaseModal:{props:['show'],template:'<div v-if="show"><slot name="header"/><slot/><slot name="footer"/></div>'}}}});wrappers.push(w);await w.setProps({show:true});await flushPromises();return w}
function button(w:ReturnType<typeof mount>,label:string){return w.findAll('button').find(b=>b.text()===label)!}
const writes=()=>vi.mocked(rpcClient.call).mock.calls.map(([r])=>r).filter(r=>['system.settings.set','assistant.budget-set'].includes(r.method))
beforeEach(()=>{vi.clearAllMocks();balance=250;allowance=0;claude=false;openai=false;vi.mocked(rpcClient.call).mockImplementation(async({method,params})=>{
 if(method==='system.settings.get')return {value:state()}
 if(method==='wallet.ecash-balance')return {balance_sats:balance}
 if(method==='assistant.budget-get')return {allowance_sats:allowance,spent_sats:0,remaining_sats:allowance}
 if(method==='assistant.budget-set')allowance=Number(params?.allowance_sats)
 return {}
})})
afterEach(()=>wrappers.splice(0).forEach(w=>w.unmount()))
describe('three-step AI connection',()=>{
 it('shows only inline funding first without writes',async()=>{const w=await modal();expect(w.text()).toContain('Step 1 of 3');expect(w.find('[data-testid="inline-top-up"]').exists()).toBe(true);expect(w.find('#ai-setup-allowance').exists()).toBe(false);expect(button(w,'Use Routstr')).toBeUndefined();expect(writes()).toHaveLength(0)})
 it('separates explicit funding, limit and connection actions and preserves drafts through Back',async()=>{
  const w=await modal();await button(w,'Next').trigger('click');await flushPromises();expect(w.text()).toContain('Step 2 of 3')
  expect(w.find('[data-testid="inline-top-up"]').exists()).toBe(false);await w.get('#ai-setup-allowance').setValue('1000')
  await button(w,'Back').trigger('click');await button(w,'Next').trigger('click');await flushPromises()
  expect((w.get('#ai-setup-allowance').element as HTMLInputElement).value).toBe('1000');expect(writes()).toHaveLength(0)
  await button(w,'Save and continue').trigger('click');await flushPromises();expect(w.text()).toContain('Step 3 of 3');expect(w.find('#ai-setup-allowance').exists()).toBe(false)
  expect(w.emitted('configured')).toBeUndefined();expect(writes().map(r=>r.method)).toEqual(['assistant.budget-set'])
  await button(w,'Use Routstr').trigger('click');await flushPromises()
  expect(writes()[1]!.params).toEqual({key:'ai_provider',value:JSON.stringify({provider:'routstr',openai_model:'',routstr_peer:'saved-peer'})});expect(w.emitted('configured')).toEqual([['routstr',undefined,[]]])
 })
 it('blocks missing funds and invalid limits without writes',async()=>{
  balance=0;const w=await modal();await button(w,'Next').trigger('click');await flushPromises();expect(w.text()).toContain('Add ecash to this node before continuing.')
  balance=250;await button(w,'Next').trigger('click');await flushPromises()
  for(const value of ['0','-1','1.5','1e3','9007199254740992']){await w.get('#ai-setup-allowance').setValue(value);await button(w,'Save and continue').trigger('click');await flushPromises();expect(w.text()).toContain('Enter a spending limit')}
  expect(writes()).toHaveLength(0)
 })
 it('rechecks allowance before connecting',async()=>{
  const w=await modal();await button(w,'Next').trigger('click');await flushPromises();await w.get('#ai-setup-allowance').setValue('100');await button(w,'Save and continue').trigger('click');await flushPromises()
  allowance=0;await button(w,'Use Routstr').trigger('click');await flushPromises();expect(w.text()).toContain('Step 2 of 3');expect(w.text()).toContain('Set a spending allowance');expect(writes().filter(r=>r.method==='system.settings.set')).toHaveLength(0)
 })
 it('uses an existing provider without reading its secret and preserves its peer',async()=>{
  claude=true;const w=await modal();await button(w,'Claude API').trigger('click');expect(w.text()).toContain('Your Claude API key from Settings is ready to use.');expect(w.find('#ai-connection-key').exists()).toBe(false)
  await w.get('form').trigger('submit');await flushPromises();expect(writes()[0]!.params).toEqual({key:'ai_provider',value:JSON.stringify({provider:'claude',openai_model:'',routstr_peer:'saved-peer'})})
 })
 it('discards unsaved keys on Back and sends replacement keys only to private settings',async()=>{
  openai=true;const w=await modal();await button(w,'OpenAI API').trigger('click');await button(w,'Change API key').trigger('click');await w.get('#ai-connection-key').setValue('discard-me');await button(w,'Back').trigger('click')
  await button(w,'OpenAI API').trigger('click');await button(w,'Change API key').trigger('click');expect((w.get('#ai-connection-key').element as HTMLInputElement).value).toBe('')
  await w.get('#ai-connection-key').setValue('private-test');await w.get('#ai-connection-model').setValue('test-model');await w.get('form').trigger('submit');await flushPromises()
  expect(writes()[0]!.params).toEqual({key:'openai_api_key',value:'private-test'});expect(JSON.stringify(w.emitted())).not.toContain('private-test');await w.setProps({show:false});expect(w.find('#ai-connection-key').exists()).toBe(false)
 })
 it('distinguishes a failed status check from absent configuration',async()=>{const w=await modal();expect(await (w.vm as any).checkNeeded()).toBe(true);vi.mocked(rpcClient.call).mockRejectedValueOnce(new Error('offline'));expect(await (w.vm as any).checkNeeded()).toBe(false);expect(writes()).toHaveLength(0)})
 it('does not reuse an OpenAI model ID for Routstr',async()=>{const w=await modal();vi.mocked(rpcClient.call).mockResolvedValue({value:{...state(),settings:{provider:'routstr',openai_model:'old-openai'}}});await (w.vm as any).syncSelection();expect(w.emitted('configured')).toEqual([['routstr',undefined,[]]])})
 it('does not advance a reopened flow when an earlier balance check finishes',async()=>{
  const w=await modal();let resolve!:(value:unknown)=>void
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>new Promise(r=>{resolve=r}))
  await button(w,'Next').trigger('click');await w.setProps({show:false});await w.setProps({show:true});await flushPromises()
  resolve({balance_sats:500});await flushPromises()
  expect(w.text()).toContain('Step 1 of 3');expect(w.find('#ai-setup-allowance').exists()).toBe(false);expect(writes()).toHaveLength(0)
 })

})
it('offers presets without saving until confirmed', async()=>{
 const w=await modal();await button(w,'Next').trigger('click');await flushPromises()
 for(const [label,value] of [['5,000','5000'],['10,000','10000'],['100,000','100000']]) {
  await button(w,label!).trigger('click');expect((w.get('#ai-setup-allowance').element as HTMLInputElement).value).toBe(value)
 }
 expect(writes()).toHaveLength(0)
 await w.get('#ai-setup-allowance').setValue('7500');await button(w,'Save and continue').trigger('click');await flushPromises()
 expect(writes()[0]!.params).toEqual({allowance_sats:7500})
})
it('offers every provider on manual reopen, including unconfigured API providers', async()=>{
 const w=await modal();(w.vm as any).showProviders();await flushPromises()
 expect(button(w,'Claude API')).toBeDefined();expect(button(w,'OpenAI API')).toBeDefined();expect(button(w,'Routstr · sats')).toBeDefined()
 expect(w.text()).not.toContain('Step 1 of 3');expect(button(w,'Close')).toBeUndefined()
 await button(w,'OpenAI API').trigger('click');expect(w.find('#ai-connection-key').exists()).toBe(true)
 await w.get('#ai-connection-key').setValue('discard-on-back');await button(w,'Back').trigger('click')
 await button(w,'OpenAI API').trigger('click');expect((w.get('#ai-connection-key').element as HTMLInputElement).value).toBe('')
 expect(writes()).toHaveLength(0)
})
