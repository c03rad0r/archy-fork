import { mount, flushPromises } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AIConnectionModal from '../AIConnectionModal.vue'
import ReceiveBitcoinModal from '../ReceiveBitcoinModal.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('@/composables/useModalHistory', () => ({ useModalHistory: vi.fn() }))
vi.mock('../WalletScanModal.vue', () => ({ default: { props: ['show'], template: '<div />' } }))
vi.mock('../ReceiveBitcoinModal.vue', () => ({ default: { props: ['show'], template: '<div />' } }))
vi.mock('@/views/settings/RoutstrBudgetSection.vue', () => ({ default: { template: '<div />' } }))
const state = () => ({ schema: 1, settings: { provider: 'routstr', openai_model: '' }, claude_configured: false, openai_configured: false, local_ready: false, routstr_remaining_sats: 100 })
function deferred<T>() { let resolve!: (v: T) => void; const promise = new Promise<T>(r => { resolve = r }); return { promise, resolve } }
const wrappers: ReturnType<typeof mount>[] = []
async function modal() { const w = mount(AIConnectionModal, { props: { show: false }, global: { stubs: { BaseModal: { props: ['show'], template: '<div v-if="show"><slot /></div>' } } } }); wrappers.push(w); await w.setProps({ show: true }); await flushPromises(); return w }
function button(w: ReturnType<typeof mount>, label: string) { return w.findAll('button').find(b => b.text() === label)! }
const writes = () => vi.mocked(rpcClient.call).mock.calls.map(([r]) => r).filter(r => r.method === 'system.settings.set')
beforeEach(() => { vi.clearAllMocks(); vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'system.settings.get' ? { value: state() } : { balance_sats: 0 }) })
afterEach(() => wrappers.splice(0).forEach(w => w.unmount()))
describe('AI setup funding refresh', () => {
  it('keeps zero funds distinct and requires a new explicit selection after funding', async () => {
    const w = await modal()
    await button(w, 'Use Routstr').trigger('click'); await flushPromises()
    expect(w.text()).toContain('Add ecash to this node before using Routstr.')
    expect(writes()).toHaveLength(0)
    await button(w, 'Add ecash with Lightning').trigger('click')
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'system.settings.get' ? { value: state() } : { balance_sats: 250 })
    w.findComponent(ReceiveBitcoinModal).vm.$emit('received'); await flushPromises()
    expect(writes()).toHaveLength(0)
    expect(w.emitted('configured')).toBeUndefined()
    await button(w, 'Use Routstr').trigger('click'); await flushPromises()
    expect(writes().map(r => r.params)).toEqual([{ key: 'ai_provider', value: JSON.stringify({ provider: 'routstr', openai_model: '', routstr_peer: '' }) }])
    expect(w.emitted('configured')).toEqual([['routstr', undefined, []]])
    expect(vi.mocked(rpcClient.call).mock.calls.every(([r]) => ['system.settings.get', 'wallet.ecash-balance', 'system.settings.set'].includes(r.method))).toBe(true)
  })
  it('does not mislabel an unavailable provider status as a missing allowance', async () => {
    const w = await modal()
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'system.settings.get') throw new Error('synthetic status outage')
      return { balance_sats: 250 }
    })
    await button(w, 'Use Routstr').trigger('click'); await flushPromises()
    expect(w.text()).toContain('Could not check AI connections')
    expect(w.text()).not.toContain('Set a spending allowance before using Routstr.')
    expect(writes()).toHaveLength(0)
  })
  it('does not overwrite a new funded balance with an older outstanding read', async () => {
    const w = await modal(); const old = deferred<{ balance_sats: number }>()
    vi.mocked(rpcClient.call).mockImplementationOnce(() => old.promise)
    await button(w, 'Routstr · sats').trigger('click')
    await button(w, 'Add ecash with Lightning').trigger('click')
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ balance_sats: 250 })
    w.findComponent(ReceiveBitcoinModal).vm.$emit('received'); await flushPromises()
    expect(w.text()).toContain('250 sats')
    old.resolve({ balance_sats: 0 }); await flushPromises()
    expect(w.text()).toContain('250 sats')
    expect(writes()).toHaveLength(0)
    expect(w.emitted('configured')).toBeUndefined()
  })
  it('reports a balance outage as unknown rather than asking the user to add funds', async () => {
    const w = await modal()
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'system.settings.get') return { value: state() }
      throw new Error('synthetic outage')
    })
    await button(w, 'Use Routstr').trigger('click'); await flushPromises()
    expect(w.text()).toContain('Could not check the ecash balance')
    expect(w.text()).not.toContain('Add ecash to this node before using Routstr.')
    expect(writes()).toHaveLength(0)
    expect(w.emitted('configured')).toBeUndefined()
  })
})
