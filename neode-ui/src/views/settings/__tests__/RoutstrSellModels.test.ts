import { describe, expect, it, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

const call = vi.fn()
const toast = { success: vi.fn(), error: vi.fn(), info: vi.fn() }
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: (req: unknown) => call(req) } }))
vi.mock('@/composables/useToast', () => ({ useToast: () => toast }))

import RoutstrSellModels from '../RoutstrSellModels.vue'

const LOCAL = {
  id: 'custom', url: 'http://llama-server:8080/v1', local: true, has_key: false,
  offers: [{ model_id: 'archy-llama', name: 'Qwen2.5 1.5B Instruct', context_length: 8192, max_completion_tokens: 1024, prompt_usd_per_million: 1, completion_usd_per_million: 2, enabled: true, quote_sats: 13 }],
}
const SPARK = { id: 'custom-2', url: 'http://192.168.88.198:8000/v1', local: false, has_key: true, offers: [] }

const PUBLISHED = {
  enabled: true, event_id: 'ab'.repeat(32), npub: 'npub1seller', endpoint: 'http://npub1seller.fips:5679/routstr', checked_at: 1_792_982_674,
  relays: [
    { url: 'wss://relay.routstr.com', accepted: true, holds_listing: true },
    { url: 'wss://nos.lol', accepted: false, holds_listing: false, error: 'blocked: rate limited' },
  ],
}
let listingReply: unknown = PUBLISHED

function backend(servers: unknown[] = [LOCAL], models: Record<string, unknown[]> = {}) {
  call.mockImplementation(async (req: { method: string; params?: { id?: string } }) => {
    if (req.method === 'routstr.selling.get') return { servers, sats_per_usd: 1250 }
    if (req.method === 'routstr.selling.server-models') return { models: models[req.params!.id!] ?? [] }
    if (req.method === 'routstr.selling.add-server') return { id: 'custom-2', models: models['custom-2'] ?? [] }
    if (req.method === 'routstr.selling.set-offers') return { servers, sats_per_usd: 1250 }
    if (req.method === 'routstr.selling.set-listing') return listingReply
    return {}
  })
}

function button(w: ReturnType<typeof mount>, label: string) {
  return w.findAll('button').find(b => b.text() === label)!
}

function sent(method: string) {
  return call.mock.calls.map(([r]) => r).filter(r => r.method === method).map(r => r.params)
}

describe('RoutstrSellModels', () => {
  beforeEach(() => { vi.clearAllMocks() })

  it('lists the local model with its price and quote', async () => {
    backend()
    const w = mount(RoutstrSellModels); await flushPromises()
    expect(w.text()).toContain('This node (Local Llama)')
    expect(w.text()).toContain('Qwen2.5 1.5B Instruct · $1 / $2 per million tokens · 13 sats up front per message')
    expect(button(w, 'Remove')).toBeUndefined()
  })

  it('connects a LAN server and sells a chosen model at a price', async () => {
    backend([LOCAL], { 'custom-2': [{ id: 'qwen2.5:7b', context_length: 32768 }, { id: 'llama3.1:8b', context_length: null }] })
    const w = mount(RoutstrSellModels); await flushPromises()
    await w.get('#sell-server-url').setValue('http://192.168.88.198:8000/v1')
    await w.get('#sell-server-key').setValue(' sk-lan ')
    await button(w, 'Connect').trigger('click'); await flushPromises()
    expect(sent('routstr.selling.add-server')).toEqual([{ url: 'http://192.168.88.198:8000/v1', api_key: 'sk-lan' }])
    // The reload after connecting does not list the new server in this fake, so open it directly.
    backend([LOCAL, SPARK], { 'custom-2': [{ id: 'qwen2.5:7b', context_length: 32768 }, { id: 'llama3.1:8b', context_length: null }] })
    const w2 = mount(RoutstrSellModels); await flushPromises()
    expect(w2.text()).toContain('Plain http')
    expect(w2.text()).toContain('API key set')
    await w2.findAll('button').filter(b => b.text() === 'Choose models')[1]!.trigger('click'); await flushPromises()
    expect(w2.text()).toContain('Server allows up to 32768')
    const boxes = w2.findAll('input[type="checkbox"]')
    await boxes[0]!.setValue(true)
    await w2.get('#name-custom-2-0').setValue('Qwen 2.5 7B (Spark)')
    await w2.get('#in-custom-2-0').setValue(0.2)
    await w2.get('#out-custom-2-0').setValue(0.6)
    // (8192 - 1024) × $0.2/M + 1024 × $0.6/M = $0.0020480 → 2.56 sats → 3 + 1.
    expect(w2.text()).toContain('Buyers send about 4 sats up front per message')
    await button(w2, 'Save').trigger('click'); await flushPromises()
    const [saved] = sent('routstr.selling.set-offers')
    expect(saved.id).toBe('custom-2')
    expect(saved.offers[0]).toEqual({
      model_id: 'qwen2.5:7b', name: 'Qwen 2.5 7B (Spark)', context_length: 8192, max_completion_tokens: 1024,
      prompt_usd_per_million: 0.2, completion_usd_per_million: 0.6, enabled: true,
    })
    expect(saved.offers[1].enabled).toBe(false)
    expect(toast.success).toHaveBeenCalledWith('Saved what this node sells')
  })

  it('warns when the up-front quote may exceed buyers’ budgets', async () => {
    backend([SPARK], { 'custom-2': [{ id: 'big', context_length: 131072 }] })
    const w = mount(RoutstrSellModels); await flushPromises()
    await button(w, 'Choose models').trigger('click'); await flushPromises()
    await w.get('#ctx-custom-2-0').setValue(131072)
    await w.get('#in-custom-2-0').setValue(3)
    expect(w.text()).toContain('That may exceed buyers’ budgets')
  })

  it('keeps the local model’s context fixed', async () => {
    backend([LOCAL], { custom: [{ id: 'archy-llama', context_length: 8192 }] })
    const w = mount(RoutstrSellModels); await flushPromises()
    await button(w, 'Choose models').trigger('click'); await flushPromises()
    expect(w.get('#ctx-custom-0').attributes('disabled')).toBeDefined()
    expect(w.text()).toContain('Set by Local Llama')
  })

  it('asks for confirmation before removing a server', async () => {
    backend([LOCAL, SPARK])
    const w = mount(RoutstrSellModels); await flushPromises()
    await button(w, 'Remove').trigger('click'); await flushPromises()
    expect(sent('routstr.selling.remove-server')).toEqual([])
    await button(w, 'Confirm remove').trigger('click'); await flushPromises()
    expect(sent('routstr.selling.remove-server')).toEqual([{ id: 'custom-2' }])
  })

  it('refuses an address without http(s) and shows server errors', async () => {
    backend()
    const w = mount(RoutstrSellModels); await flushPromises()
    await w.get('#sell-server-url').setValue('192.168.88.198:8000')
    await button(w, 'Connect').trigger('click'); await flushPromises()
    expect(sent('routstr.selling.add-server')).toEqual([])
    expect(w.text()).toContain('e.g. http://192.168.1.50:8000/v1')
    call.mockRejectedValueOnce(new Error('Could not reach the server; check the address and that it is running'))
    await w.get('#sell-server-url').setValue('http://192.168.88.199:8000')
    await button(w, 'Connect').trigger('click'); await flushPromises()
    expect(w.text()).toContain('Could not reach the server')
  })

  it('explains when Routstr Provider is missing', async () => {
    call.mockRejectedValue(new Error('Routstr Provider is not installed'))
    const w = mount(RoutstrSellModels); await flushPromises()
    expect(w.text()).toContain('Routstr Provider is not installed')
    expect(button(w, 'Retry').exists()).toBe(true)
  })

  it('publishes the Nostr listing only after confirmation and shows each relay', async () => {
    backend()
    listingReply = PUBLISHED
    const w = mount(RoutstrSellModels); await flushPromises()
    expect(w.text()).toContain('Announce on Nostr')
    await button(w, 'Publish listing').trigger('click'); await flushPromises()
    expect(sent('routstr.selling.set-listing')).toEqual([])
    expect(w.text()).toContain('This publishes to public relays')
    await button(w, 'Confirm publish').trigger('click'); await flushPromises()
    expect(sent('routstr.selling.set-listing')).toEqual([{ enabled: true }])
    expect(toast.success).toHaveBeenCalledWith('Listing published; 1 of 2 relays have it')
    expect(w.text()).toContain('http://npub1seller.fips:5679/routstr')
    expect(w.text()).toContain('wss://relay.routstr.comHas the listing')
    expect(w.text()).toContain('Refused: blocked: rate limited')
    expect(button(w, 'Publish again').exists()).toBe(true)
  })

  it('withdraws a published listing and reports relays that still show it', async () => {
    call.mockImplementation(async (req: { method: string }) => {
      if (req.method === 'routstr.selling.get') return { servers: [LOCAL], sats_per_usd: 1250, listing: PUBLISHED }
      if (req.method === 'routstr.selling.set-listing') return {
        enabled: false,
        relays: [
          { url: 'wss://relay.routstr.com', accepted: true, holds_listing: false },
          { url: 'wss://relay.damus.io', accepted: true, holds_listing: true },
        ],
      }
      return {}
    })
    const w = mount(RoutstrSellModels); await flushPromises()
    await button(w, 'Withdraw listing').trigger('click'); await flushPromises()
    expect(sent('routstr.selling.set-listing')).toEqual([{ enabled: false }])
    expect(w.text()).toContain('Listing gone')
    expect(w.text()).toContain('Still shows the listing')
    expect(button(w, 'Withdraw listing')).toBeUndefined()
  })

  it('shows why publishing failed', async () => {
    backend()
    const w = mount(RoutstrSellModels); await flushPromises()
    call.mockRejectedValueOnce(new Error('Selling AI: Nothing is for sale yet; choose a model and a price first'))
    await button(w, 'Publish listing').trigger('click')
    await button(w, 'Confirm publish').trigger('click'); await flushPromises()
    expect(w.text()).toContain('Nothing is for sale yet')
  })
})
