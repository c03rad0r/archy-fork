import { describe, expect, it, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

const call = vi.fn()
const toast = { success: vi.fn(), error: vi.fn(), info: vi.fn() }
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: (req: unknown) => call(req) } }))
vi.mock('@/composables/useToast', () => ({ useToast: () => toast }))

import RoutstrMeshSection from '../RoutstrMeshSection.vue'

const PEER = 'npub1' + 'q'.repeat(58)
const OWN = 'npub1' + 'p'.repeat(58)

function backend(selling: { enabled: boolean } | null, provider = { provider: 'routstr', openai_model: 'gpt-x', routstr_peer: '' }) {
  call.mockImplementation(async (req: { method: string; params?: { key?: string } }) => {
    if (req.method === 'fips.status') return { npub: OWN }
    if (req.method === 'system.settings.get' && req.params?.key === 'routstr_selling') return { value: selling }
    if (req.method === 'system.settings.get' && req.params?.key === 'ai_provider') return { value: provider }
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

  it('offers a retry when settings cannot be loaded', async () => {
    call.mockRejectedValue(new Error('node unreachable'))
    const w = mount(RoutstrMeshSection); await flushPromises()
    expect(w.text()).toContain('node unreachable')
    expect(button(w, 'Retry').exists()).toBe(true)
  })
})
