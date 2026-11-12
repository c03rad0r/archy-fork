import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import Web5ConnectedNodes from '../Web5ConnectedNodes.vue'
import { rpcClient } from '@/api/rpc-client'

enableAutoUnmount(afterEach)

const leaveRoute = vi.hoisted(() => ({ callback: () => {} }))
const pushRoute = vi.hoisted(() => vi.fn())
vi.mock('vue-router', () => ({
  onBeforeRouteLeave: (callback: () => void) => { leaveRoute.callback = callback },
  useRouter: () => ({ push: pushRoute }),
}))

vi.mock('vue-i18n', () => ({
  useI18n: () => ({ t: (key: string) => key }),
}))

vi.mock('@/api/rpc-client', () => ({
  rpcClient: {
    listPeers: vi.fn(() => new Promise(() => {})),
    federationListNodes: vi.fn().mockResolvedValue({ nodes: [] }),
    federationListPendingRequests: vi.fn().mockResolvedValue({ requests: [] }),
    checkPeerReachable: vi.fn().mockResolvedValue({ reachable: false }),
    call: vi.fn(),
  },
}))

vi.mock('@/composables/useMessageToast', () => ({
  useMessageToast: () => ({
    loadReceivedMessages: vi.fn(),
  }),
}))

vi.mock('@/stores/web5Badge', () => ({
  useWeb5BadgeStore: () => ({ pendingRequestCount: 0 }),
}))

vi.mock('@/stores/app', () => ({
  useAppStore: () => ({ peerHealth: {} }),
}))

vi.mock('@/composables/useModalKeyboard', () => ({
  useModalKeyboard: vi.fn(),
}))

describe('Web5ConnectedNodes', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    sessionStorage.clear()
  })

  it('uses the shared secondary-tab treatment without handing a swipe to the dashboard', async () => {
    const wrapper = mount(Web5ConnectedNodes)
    const strip = wrapper.get('[aria-label="Connected nodes sections"]')
    expect(strip.classes()).toContain('connected-node-tabs')
    expect(strip.attributes()).toHaveProperty('data-no-parent-swipe')
    const tabs = strip.findAll('button')
    expect(tabs).toHaveLength(3)
    expect(tabs.every(tab => tab.classes().includes('connected-node-tab'))).toBe(true)
    expect(tabs.map(tab => tab.attributes('aria-pressed'))).toEqual(['true', 'false', 'false'])
    await tabs[1]!.trigger('click')
    expect(tabs.map(tab => tab.attributes('aria-pressed'))).toEqual(['false', 'true', 'false'])
  })

  it('uses full-width paired mobile rows and a text refresh control', async () => {
    const wrapper = mount(Web5ConnectedNodes)
    const nav = wrapper.get('nav[aria-label="Node connections"]')
    expect(nav.text()).toContain('My connections')
    expect(nav.text()).toContain('Find Nodes')
    expect(nav.text()).toContain('Map')
    expect(nav.text()).not.toContain('Network Map')
    const mobileRows = nav.findAll('div.grid.grid-cols-2')
    expect(mobileRows).toHaveLength(2)
    expect(mobileRows.every(row => row.findAll('button').length === 2)).toBe(true)
    expect(mobileRows.flatMap(row => row.findAll('button')).every(button => button.classes().includes('w-full'))).toBe(true)
    await nav.findAll('button')[0]!.trigger('click')
    await nav.findAll('button')[1]!.trigger('click')
    await nav.findAll('button')[2]!.trigger('click')
    expect(pushRoute.mock.calls.map(([route]) => route.query.view)).toEqual(['connected', 'discover', 'map'])
    expect(nav.findAll('button')[3]!.attributes('aria-label')).toBe('Refresh connected nodes')
    expect(nav.findAll('button')[3]!.text()).toBe('Refresh')
  })

  it('shows a loading state for empty trusted nodes while peers are loading', async () => {
    const wrapper = mount(Web5ConnectedNodes)

    wrapper.vm.loadPeers()
    await wrapper.vm.$nextTick()

    expect(wrapper.text()).toContain('common.loading')
    expect(wrapper.text()).not.toContain('web5.noPeers')
  })

  it('keeps connection requests visible while refresh is pending or fails', async () => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({
      requests: [{
        id: 'req-1',
        from_did: 'did:key:alice',
        from_pubkey: 'alice-pubkey',
        message: 'Please connect',
        created_at: '2026-06-10T10:00:00Z',
      }],
    })

    const wrapper = mount(Web5ConnectedNodes)
    await (wrapper.vm as unknown as { loadConnectionRequests: () => Promise<void> }).loadConnectionRequests()

    expect(wrapper.text()).toContain('Please connect')

    vi.mocked(rpcClient.call).mockReturnValueOnce(new Promise((_, reject) => {
      setTimeout(() => reject(new Error('offline')), 0)
    }))

    const refresh = (wrapper.vm as unknown as { loadConnectionRequests: () => Promise<void> }).loadConnectionRequests()
    await wrapper.vm.$nextTick()

    expect(wrapper.text()).toContain('Please connect')
    expect(wrapper.text()).toContain('common.loading')

    await refresh

    expect(wrapper.text()).toContain('Please connect')
  })
  it('shows Nostr requests beside legacy requests without requiring discovery first', async () => {
    vi.mocked(rpcClient.call).mockResolvedValue({ requests: [] })
    vi.mocked(rpcClient.federationListPendingRequests).mockResolvedValueOnce({ requests: [{
      id: 'nostr-1', from_did: 'did:key:yaya', from_name: 'Yaya', from_nostr_npub: 'npub1yaya',
      from_nostr_pubkey: 'abc', message: null, received_at: new Date().toISOString(), state: 'approved', outbound: false,
    }] })
    const wrapper = mount(Web5ConnectedNodes)
    await wrapper.vm.loadConnectionRequests()
    expect(wrapper.text()).toContain('Yaya')
    expect(wrapper.text()).toContain('Approved — connecting')
    expect(wrapper.text()).not.toContain('web5.noRequests')
  })

  it('renders direct peers while federation is slow and distinguishes probe failure from unreachable', async () => {
    vi.mocked(rpcClient.listPeers).mockResolvedValueOnce({ peers: [
      { onion: 'online.onion', pubkey: 'online', name: 'Available node' },
      { onion: 'failed.onion', pubkey: 'failed', name: 'Query failed' },
      { onion: 'offline.onion', pubkey: 'offline', name: 'No route' },
    ] })
    let finish!: (value: { nodes: [] }) => void
    vi.mocked(rpcClient.federationListNodes).mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    vi.mocked(rpcClient.checkPeerReachable).mockImplementation(async onion => {
      if (onion === 'failed.onion') throw new Error('unauthorized')
      return { onion, reachable: onion === 'online.onion' }
    })
    const wrapper = mount(Web5ConnectedNodes)
    const load = wrapper.vm.loadPeers()
    await flushPromises()
    expect(wrapper.text()).toContain('Available node')
    expect(wrapper.text()).toContain('Status unknown')
    finish({ nodes: [] })
    await load
    await flushPromises()
    expect(wrapper.text()).toContain('Online · Last seen just now')
    expect(wrapper.text()).toContain('Unreachable · No confirmed contact')
    expect(wrapper.text()).toContain('Status unknown · No confirmed contact')
    expect(wrapper.text()).not.toContain('Offline for')
  })

  it('aborts probes before the next route loads and ignores their late replies', async () => {
    vi.mocked(rpcClient.listPeers).mockResolvedValueOnce({ peers: [
      { onion: 'slow.onion', pubkey: 'slow', name: 'Slow node' },
    ] })
    let reply!: (value: { onion: string; reachable: boolean }) => void
    vi.mocked(rpcClient.checkPeerReachable).mockReturnValueOnce(new Promise(resolve => { reply = resolve }))
    const wrapper = mount(Web5ConnectedNodes)
    await wrapper.vm.loadPeers()
    const signal = vi.mocked(rpcClient.checkPeerReachable).mock.calls[0]![1]!
    expect(signal.aborted).toBe(false)
    leaveRoute.callback()
    expect(signal.aborted).toBe(true)
    reply({ onion: 'slow.onion', reachable: true })
    await flushPromises()
    expect(wrapper.text()).toContain('Status unknown')
    expect(wrapper.text()).not.toContain('Online ·')
    expect(wrapper.text()).toContain('Slow node')
  })

})
