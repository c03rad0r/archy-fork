import { test } from 'node:test'
import assert from 'node:assert/strict'
import { aiSetupRpc as rpc } from './ai-setup.js'
test('first-use reads report no configured provider or allowance without funding anything', () => {
 const state = {}
 const status = rpc('system.settings.get', {key:'ai_provider_status'},state).value
 assert.equal(status.schema,1)
 assert.equal(status.local_ready,false)
 assert.equal(status.claude_configured,false)
 assert.equal(status.openai_configured,false)
 assert.equal(status.routstr_remaining_sats,0)
 assert.deepEqual(rpc('assistant.budget-get',{},state),{allowance_sats:0,spent_sats:0,remaining_sats:0})
})
test('budget and provider selection stay scoped to the visitor; secret material is discarded', () => {
 const a={}, b={}
 rpc('assistant.budget-set',{allowance_sats:100},a)
 rpc('system.settings.set',{key:'openai_api_key',value:'mock-secret-do-not-store'},a)
 rpc('system.settings.set',{key:'ai_provider',value:JSON.stringify({provider:'openai',openai_model:'test-model'})},a)
 assert.equal(rpc('system.settings.get',{key:'ai_provider_status'},a).value.settings.provider,'openai')
 assert.equal(rpc('system.settings.get',{key:'ai_provider_status'},a).value.routstr_remaining_sats,100)
 assert.equal(rpc('system.settings.get',{key:'ai_provider_status'},b).value.openai_configured,false)
 assert.equal(JSON.stringify(a).includes('mock-secret-do-not-store'),false)
})
test('invalid allowance and provider writes leave existing state intact', () => {
 const state={}
 rpc('assistant.budget-set',{allowance_sats:100},state)
 for(const value of [-1, 1.5, Number.MAX_SAFE_INTEGER+1, '10']) assert.throws(()=>rpc('assistant.budget-set',{allowance_sats:value},state))
 assert.throws(()=>rpc('system.settings.set',{key:'ai_provider',value:'{"provider":"unknown"}'},state))
 assert.equal(rpc('assistant.budget-get',{},state).allowance_sats,100)
 assert.equal(rpc('unrelated.method',{},state),undefined)
})
