import { describe, expect, it, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

const call = vi.fn()
const toast = { success: vi.fn(), error: vi.fn(), info: vi.fn() }
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: (req: unknown) => call(req) } }))
vi.mock('@/composables/useToast', () => ({ useToast: () => toast }))

import RoutstrMeshSection from '../RoutstrMeshSection.vue'

const PEER = 'npub1' + 'q'.repeat(58)
const OWN = 'npub1' + 'p'.repeat(58)

const STATUS = { enabled: true, sales: { requests: 6, earned_sats: 17, last_sale_at: 1792937840 }, payout: { held_sats: 17, payout_minimum_sats: 210, payout_address: 'node@minibits.cash' }, payout_error: null }

const SELLERS = [{ name: 'archy-x250-pa3', npub: PEER, trust_level: 'trusted', models: [{ id: 'archy-llama', name: 'Qwen2.5 1.5B Instruct', quote_sats: 13 }] }]

function backend(selling: { enabled: boolean } | null, provider = { provider: 'routstr', openai_model: 'gpt-x', routstr_peer: '' }, status: unknown = STATUS, sellers: unknown[] = SELLERS) {
  call.mockImplementation(async (req: { method: string; params?: { key?: string } }) => {
    if (req.method === 'fips.status') return { npub: OWN }
    if (req.method === 'system.settings.get' && req.params?.key === 'routstr_selling') return { value: selling }
    if (req.method === 'system.settings.get' && req.params?.key === 'ai_provider') return { value: provider }
    if (req.method === 'system.settings.get' && req.params?.key === 'routstr_selling_status') return { value: status }
    if (req.method === 'routstr.find-sellers') return { sellers }
    return { saved: true }
  })
}

function writes() {
  return call.mock.calls.map(([r]) => r).filter(r => r.method === 'system.settings.set').map(r => r.params)
}

function button(w: ReturnType<typeof mount>, label: string) {
  return w.findAll('button').find(b => b.text() === label)!
}

describe('RoutstrMeshSection', () => {
  beforeEach(() => { vi.clearAllMocks() })

  it('shows selling off by default and turns it on only when asked', async () => {
    backend(null)
    const w = mount(RoutstrMeshSection); await flushPromises()
    expect(w.text()).toContain('off')
    expect(w.text()).toContain(OWN)
    expect(writes()).toEqual([])
    await button(w, 'Start selling').trigger('click'); await flushPromises()
    expect(writes()).toEqual([{ key: 'routstr_selling', value: JSON.stringify({ enabled: true }) }])
    expect(button(w, 'Stop selling').exists()).toBe(true)
  })

  it('saves a peer without changing the chosen provider or model', async () => {
    backend({ enabled: false })
    const w = mount(RoutstrMeshSection); await flushPromises()
    await w.get('#routstr-peer').setValue(PEER)
    await button(w, 'Save').trigger('click'); await flushPromises()
    expect(writes()).toEqual([{ key: 'ai_provider', value: JSON.stringify({ provider: 'routstr', openai_model: 'gpt-x', routstr_peer: PEER }) }])
    expect(button(w, 'Use public network').exists()).toBe(true)
  })

  it('refuses a malformed address without saving', async () => {
    backend({ enabled: false })
    const w = mount(RoutstrMeshSection); await flushPromises()
    await w.get('#routstr-peer').setValue('http://example.com')
    expect(w.text()).toContain('npub1… (63 characters)')
    await button(w, 'Save').trigger('click'); await flushPromises()
    expect(writes()).toEqual([])
  })

  it('shows earnings and progress to the next payout while selling', async () => {
    backend({ enabled: true })
    const w = mount(RoutstrMeshSection); await flushPromises()
    expect(w.text()).toContain('Earned (sats)')
    expect(w.text()).toContain('17 / 210 sats')
    expect(w.text()).toContain('node@minibits.cash')
    expect(w.get('[role="progressbar"]').attributes('aria-valuenow')).toBe('8')
  })

  it('explains when payout status is unavailable', async () => {
    backend({ enabled: true }, undefined, { ...STATUS, payout: null, payout_error: 'Routstr Provider is not installed' })
    const w = mount(RoutstrMeshSection); await flushPromises()
    expect(w.text()).toContain('Payout status unavailable: Routstr Provider is not installed')
  })

  it('hides earnings for a node that never sold', async () => {
    backend({ enabled: false }, undefined, { ...STATUS, enabled: false, sales: { requests: 0, earned_sats: 0, last_sale_at: null } })
    const w = mount(RoutstrMeshSection); await flushPromises()
    expect(w.text()).not.toContain('Earned (sats)')
  })

  it('finds federation sellers and buys from one without typing an address', async () => {
    backend({ enabled: false })
    const w = mount(RoutstrMeshSection); await flushPromises()
    await button(w, 'Find sellers').trigger('click'); await flushPromises()
    expect(w.text()).toContain('Qwen2.5 1.5B Instruct · 13 sats up front per message')
    await button(w, 'Buy from archy-x250-pa3').trigger('click'); await flushPromises()
    expect(writes()).toEqual([{ key: 'ai_provider', value: JSON.stringify({ provider: 'routstr', openai_model: 'gpt-x', routstr_peer: PEER }) }])
    expect(w.text()).toContain('in use')
  })

  it('says so when no federation node is selling', async () => {
    backend({ enabled: false }, undefined, undefined, [])
    const w = mount(RoutstrMeshSection); await flushPromises()
    await button(w, 'Find sellers').trigger('click'); await flushPromises()
    expect(w.text()).toContain('No node in your federation is selling AI right now.')
  })

  it('offers a retry when settings cannot be loaded', async () => {
    call.mockRejectedValue(new Error('node unreachable'))
    const w = mount(RoutstrMeshSection); await flushPromises()
    expect(w.text()).toContain('node unreachable')
    expect(button(w, 'Retry').exists()).toBe(true)
  })
})
