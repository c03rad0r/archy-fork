import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import HardwareMarketplace from '../HardwareMarketplace.vue'
import { finalizeEvent } from 'nostr-tools/pure'

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call } }))
vi.mock('@/utils/hardwareMarketplacePolicy', () => ({
  MARKETPLACE_RELAY_URL: 'wss://relay.invalid',
  HARDWARE_SELLER_PUBKEYS: ['56b328b30c8bf5839e24058747879408bdb36241dc9c2e7c619faa12b2920967'],
}))

class Relay extends EventTarget {
  static instances: Relay[] = []
  send = vi.fn()
  close = vi.fn(() => this.dispatchEvent(new Event('close')))
  url: string
  constructor(url: string) { super(); this.url = url; Relay.instances.push(this) }
  frame(packet: unknown) { this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify(packet) })) }
}
let wrapper: ReturnType<typeof mount>
async function open() {
  await wrapper.find('button').trigger('click')
  await flushPromises()
}
async function close() {
  await wrapper.findAll('button').find(button => button.text() === 'Close')!.trigger('click')
}
async function populate() {
  await open()
  const relay = Relay.instances[Relay.instances.length - 1]!
  relay.frame(['EVENT', 'archy-router-1', finalizeEvent({ kind: 30402, created_at: Math.floor(Date.now()/1000), content: 'OpenWrt router', tags: [['d','review-previous'], ['title','Previous router']] }, new Uint8Array(32).fill(9))])
  relay.frame(['EOSE', 'archy-router-1'])
  await flushPromises()
  expect(wrapper.text()).toContain('Previous router')
}
beforeEach(() => {
  call.mockReset()
  Relay.instances = []
  vi.stubEnv('DEV', false)
  vi.stubGlobal('WebSocket', Relay)
  call.mockResolvedValue({ relays: [{ url: 'wss://relay.invalid', enabled: true }] })
  wrapper = mount(HardwareMarketplace)
})
afterEach(() => { wrapper.unmount(); vi.unstubAllGlobals(); vi.unstubAllEnvs() })

describe('hardware discovery fresh-search truthfulness', () => {
  it('does not open a relay when a pending lookup settles after close', async () => {
    let resolve!: (value: unknown) => void
    call.mockReturnValueOnce(new Promise(done => { resolve = done }))
    await open(); await close()
    resolve({ relays: [{ url: 'wss://relay.invalid' }] }); await flushPromises()
    expect(Relay.instances).toHaveLength(0)
    expect(wrapper.findAll('article')).toHaveLength(0)
  })
  it('never substitutes production sample offers on an initial failed lookup', async () => {
    call.mockRejectedValueOnce(new Error('offline'))
    await open()
    expect(wrapper.findAll('article')).toHaveLength(0)
    expect(wrapper.text()).toContain('Unable to load Nostr relay settings')
    expect(wrapper.text()).not.toContain('Development preview')
    expect(Relay.instances).toHaveLength(0)
  })
  it('distinguishes a failed configuration lookup from an empty configured relay list and can recover', async () => {
    await populate(); await close()
    call.mockRejectedValueOnce(new Error('offline'))
    await open()
    expect(wrapper.findAll('article')).toHaveLength(0)
    expect(wrapper.text()).toContain('Unable to load Nostr relay settings')
    expect(wrapper.text()).not.toContain('The Archipelago listings relay is not enabled')
    await close(); await open()
    const relay = Relay.instances[Relay.instances.length - 1]!
    relay.frame(['EOSE', 'archy-router-5']); await flushPromises()
    expect(wrapper.text()).toContain('No active OpenWrt router listings')
    expect(wrapper.text()).not.toContain('Unable to load configured Nostr relays')
  })
  it('clears previous offers while reopening and shows an empty configuration instead of stale stock', async () => {
    await populate(); await close()
    let resolve!: (value: unknown) => void
    call.mockReturnValueOnce(new Promise(done => { resolve = done }))
    await open()
    expect(wrapper.findAll('article')).toHaveLength(0)
    expect(wrapper.text()).toContain('Searching relays for products')
    resolve({ relays: [] }); await flushPromises()
    expect(wrapper.findAll('article')).toHaveLength(0)
    expect(wrapper.text()).toContain('The Archipelago listings relay is not enabled')
    expect(wrapper.text()).not.toContain('Development preview')
  })
})
