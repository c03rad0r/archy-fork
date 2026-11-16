import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import HardwareMarketplace from '../HardwareMarketplace.vue'
import { finalizeEvent } from 'nostr-tools/pure'

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call } }))
vi.mock('@/utils/hardwareMarketplacePolicy', () => ({
  MARKETPLACE_RELAY_URL: 'wss://relay.invalid',
  HARDWARE_SELLER_PUBKEYS: ['1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f'],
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
function finishListing() {
  const relay = Relay.instances[Relay.instances.length - 1]!
  relay.frame(['EVENT', 'archy-router-1', finalizeEvent({ kind: 30402, created_at: Math.floor(Date.now() / 1000), content: 'OpenWrt router', tags: [['d', 'current'], ['title', 'Current router']] }, new Uint8Array(32).fill(1))])
  relay.frame(['EOSE', 'archy-router-1'])
}

beforeEach(() => {
  call.mockReset()
  Relay.instances = []
  vi.stubEnv('DEV', false)
  vi.stubGlobal('WebSocket', Relay)
  call.mockResolvedValue({ relays: [{ url: 'wss://relay.invalid', enabled: true }] })
  wrapper = mount(HardwareMarketplace, { global: { stubs: { BaseModal: { props: ['show', 'title'], template: '<section v-if="show" role="dialog"><h2>{{ title }}</h2><slot /></section>' } } } })
})
afterEach(() => { wrapper.unmount(); vi.unstubAllGlobals(); vi.unstubAllEnvs() })

describe('hardware discovery request lifecycle', () => {
  it('subscribes only to the marketplace relay and ignores signed offers from other sellers', async () => {
    call.mockResolvedValue({ relays: [
      { url: 'wss://other.invalid', enabled: true },
      { url: 'wss://relay.invalid', enabled: true },
    ] })
    await open()
    expect(Relay.instances.map(relay => relay.url)).toEqual(['wss://relay.invalid'])
    const relay = Relay.instances[0]!
    relay.dispatchEvent(new Event('open'))
    expect(JSON.parse(relay.send.mock.calls[0]![0])[2].authors).toEqual([
      '1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f',
    ])
    relay.frame(['EVENT', 'archy-router-1', finalizeEvent({
      kind: 30402, created_at: Math.floor(Date.now() / 1000), content: 'OpenWrt router',
      tags: [['d', 'foreign'], ['title', 'Foreign router']],
    }, new Uint8Array(32).fill(2))])
    relay.frame(['EOSE', 'archy-router-1'])
    await flushPromises()
    expect(wrapper.text()).not.toContain('Foreign router')
  })
  it('finishes discovery and labels signed offers truthfully when their source link is unavailable', async () => {
    await open()
    const relay = Relay.instances[0]!
    relay.frame(['EVENT', 'archy-router-1', finalizeEvent({ kind: 30402, created_at: Math.floor(Date.now() / 1000), content: 'OpenWrt router', tags: [['d', 'é'.repeat(128)], ['title', 'Unencodable router']] }, new Uint8Array(32).fill(1))])
    finishListing(); await flushPromises()
    expect(wrapper.findAll('article')).toHaveLength(2)
    expect(wrapper.text()).not.toContain('Loading router listings')
    await wrapper.get('button[aria-label="View Unencodable router"]').trigger('click')
    const modal = wrapper.get('[role="dialog"]')
    expect(modal.text()).toContain('Signature verified for this public key, not the seller')
    expect(modal.text()).toContain('Source link unavailable')
    expect(modal.text()).not.toContain('Development example')
    expect(modal.find('a').exists()).toBe(false)
  })
  it('shows source listings, but clears them when a new search cannot load relays', async () => {
    await open(); finishListing(); await flushPromises()
    expect(wrapper.text()).toContain('Current router')
    await wrapper.findAll('button').find(button => button.text() === 'Close')!.trigger('click')
    call.mockRejectedValueOnce(new Error('offline'))
    await open()
    expect(wrapper.text()).not.toContain('Current router')
    expect(wrapper.text()).toContain('Unable to load Nostr relay settings')
  })
  it('never substitutes sample listings in production with no configured relay', async () => {
    call.mockResolvedValue({ relays: [] })
    await open()
    expect(wrapper.findAll('article')).toHaveLength(0)
    expect(wrapper.text()).toContain('The Archipelago listings relay is not enabled')
    expect(wrapper.text()).not.toContain('Development preview')
    expect(Relay.instances).toHaveLength(0)
  })
  it('does not open a relay after closing while configuration is pending', async () => {
    let resolve!: (value: unknown) => void
    call.mockReturnValueOnce(new Promise(done => { resolve = done }))
    await open()
    await wrapper.findAll('button').find(button => button.text() === 'Close')!.trigger('click')
    resolve({ relays: [{ url: 'wss://relay.invalid' }] }); await flushPromises()
    expect(Relay.instances).toHaveLength(0)
  })
  it('ignores listings and completion for another subscription', async () => {
    await open()
    const relay = Relay.instances[0]!
    relay.frame(['EVENT', 'other-subscription', { id: 'foreign', pubkey: 'seller', content: 'OpenWrt router', tags: [['title', 'Wrong subscription router']] }])
    relay.frame(['EOSE', 'other-subscription'])
    await flushPromises()
    expect(relay.close).not.toHaveBeenCalled()
    finishListing(); await flushPromises()
    expect(wrapper.text()).toContain('Current router')
    expect(wrapper.text()).not.toContain('Wrong subscription router')
  })
  it('opens source details without treating signed seller claims as endorsed', async () => {
    await open(); finishListing(); await flushPromises()
    await wrapper.get('button[aria-label="View Current router"]').trigger('click')
    expect(wrapper.get('[role="dialog"]').text()).toContain('Signature verified for this public key, not the seller')
    expect(wrapper.get('[role="dialog"] a').attributes('href')).toMatch(/^nostr:naddr1/)
    expect(wrapper.text()).not.toContain('Listing details are next')
  })
  it('cancels the previous search when switching hardware categories', async () => {
    await open()
    const old = Relay.instances[0]!
    await wrapper.setProps({ kind: 'phone' }); await flushPromises()
    expect(old.close).toHaveBeenCalled()
    finishListing(); await flushPromises() // old subscription must not finish the new search
    const current = Relay.instances[Relay.instances.length - 1]!
    expect(current.close).not.toHaveBeenCalled()
    current.frame(['EVENT', 'archy-phone-2', finalizeEvent({ kind: 30402, created_at: Math.floor(Date.now() / 1000), content: 'Pixel phone', tags: [['d', 'phone'], ['title', 'Current Pixel']] }, new Uint8Array(32).fill(1))])
    current.frame(['EOSE', 'archy-phone-2']); await flushPromises()
    expect(wrapper.text()).toContain('Current Pixel')
    expect(wrapper.text()).not.toContain('Current router')
  })
  it('distinguishes an incomplete relay response from an empty valid search', async () => {
    await open()
    Relay.instances[0]!.close(); await flushPromises()
    expect(wrapper.text()).toContain('The Archipelago listings relay did not complete discovery')
    expect(wrapper.text()).not.toContain('No active OpenWrt router listings')
  })
  it('ignores a delayed socket-open event after closing discovery', async () => {
    await open()
    const relay = Relay.instances[0]!
    await wrapper.findAll('button').find(button => button.text() === 'Close')!.trigger('click')
    relay.dispatchEvent(new Event('open'))
    expect(relay.send).not.toHaveBeenCalled()
  })
  it('closes relay connections on unmount', async () => {
    await open()
    wrapper.unmount()
    expect(Relay.instances[0]!.close).toHaveBeenCalled()
  })
})
