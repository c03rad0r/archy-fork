import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { describe, expect, it, vi } from 'vitest'
import Cloud from '../Cloud.vue'
import { rpcClient } from '@/api/rpc-client'

const routeFixture = vi.hoisted(() => ({ name: 'cloud', path: '/dashboard/cloud', fullPath: '/dashboard/cloud', query: {} as Record<string, string> }))
const leave = vi.hoisted(() => ({ callback: () => {} }))

vi.mock('vue-router', () => ({
  onBeforeRouteLeave: (callback: () => void) => { leave.callback = callback },
  useRoute: () => routeFixture,
  useRouter: () => ({ push: vi.fn(), afterEach: vi.fn() }),
  onBeforeRouteUpdate: vi.fn(),
  RouterLink: { name: 'RouterLink', props: ['to'], template: '<a><slot /></a>' },
}))

vi.mock('@/stores/app', () => ({
  useAppStore: () => ({ packages: {} }),
}))

vi.mock('@/api/rpc-client', () => ({
  rpcClient: {
    federationListNodes: vi.fn(),
    call: vi.fn().mockResolvedValue({ items: [] }),
  },
}))

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function makePeer() {
  return {
    did: 'did:key:peer',
    pubkey: 'peer',
    onion: 'peer.onion',
    name: 'Peer Alpha',
    trust_level: 'trusted',
    added_at: '2026-06-10T10:00:00Z',
  }
}

describe('Cloud peer list', () => {
  it('cancels active scans before navigation and never starts queued peers after leaving', async () => {
    sessionStorage.clear()
    vi.clearAllMocks()
    const peers = Array.from({ length: 8 }, (_, i) => ({ ...makePeer(), onion: `scan-${i}.onion` }))
    vi.mocked(rpcClient.federationListNodes).mockResolvedValue({ nodes: peers })
    const signals: AbortSignal[] = []
    vi.mocked(rpcClient.call).mockImplementation((async (request) => {
      if (request.method !== 'content.browse-peer') return { items: [] }
      const signal = request.signal!
      signals.push(signal)
      return new Promise((_resolve, reject) => signal.addEventListener('abort', () => {
        reject(new DOMException('Cancelled', 'AbortError'))
      }, { once: true }))
    }) as typeof rpcClient.call)
    const wrapper = mount(Cloud, { global: { plugins: [createPinia()] } })
    await flushPromises()
    expect(signals).toHaveLength(3)
    leave.callback()
    await flushPromises()
    expect(signals.every(signal => signal.aborted)).toBe(true)
    expect(signals).toHaveLength(3)
    wrapper.unmount()
    vi.mocked(rpcClient.call).mockResolvedValue({ items: [] })
    sessionStorage.clear()
  })

  it('keeps peer nodes visible while refresh is pending or fails', async () => {
    vi.mocked(rpcClient.federationListNodes).mockResolvedValueOnce({ nodes: [makePeer()] })

    const wrapper = mount(Cloud, { global: { plugins: [createPinia()] } })
    await flushPromises()

    expect(wrapper.text()).toContain('Peer Alpha')
    expect(wrapper.text()).not.toContain('No peers yet')

    const pending = deferred<{ nodes: [] }>()
    vi.mocked(rpcClient.federationListNodes).mockReturnValueOnce(pending.promise)

    const refresh = (wrapper.vm as unknown as { loadPeers: () => Promise<void> }).loadPeers()
    await wrapper.vm.$nextTick()

    expect(wrapper.text()).toContain('Peer Alpha')
    expect(wrapper.text()).toContain('Refreshing peer nodes...')
    expect(wrapper.text()).not.toContain('No peers yet')

    pending.reject(new Error('offline'))
    await refresh
    await flushPromises()

    expect(wrapper.text()).toContain('Peer Alpha')
    expect(wrapper.text()).toContain('offline')
    expect(wrapper.text()).not.toContain('Refreshing peer nodes...')
    expect(wrapper.text()).not.toContain('No peers yet')
  })
})

it('loads paid files once when returning directly to the selected paid tab', async () => {
  routeFixture.query = { tab: 'paid', category: 'music' }
  vi.mocked(rpcClient.federationListNodes).mockResolvedValue({ nodes: [] })
  vi.mocked(rpcClient.call).mockClear().mockResolvedValue({ items: [] })
  const wrapper = mount(Cloud, { global: { plugins: [createPinia()] } })
  await flushPromises()
  const ownedCalls = vi.mocked(rpcClient.call).mock.calls.filter(([call]) => call.method === 'content.owned-list')
  expect(ownedCalls).toHaveLength(1)
  expect(wrapper.text()).toContain('Nothing purchased yet')
  wrapper.unmount()
  routeFixture.query = {}
})

it('filters purchased files by category using the shared file icons', async () => {
  routeFixture.query = { tab: 'paid', category: 'all' }
  vi.mocked(rpcClient.federationListNodes).mockResolvedValue({ nodes: [] })
  const items = [
    { filename: 'photo.jpg', mime_type: 'image/jpeg' },
    { filename: 'movie.mp4', mime_type: 'video/mp4' },
    { filename: 'song.mp3', mime_type: 'audio/mpeg' },
  ].map((item, index) => ({ ...item, onion: 'fixture', content_id: String(index), size_bytes: 1024, paid_sats: 2, purchased_at: '' }))
  vi.mocked(rpcClient.call).mockImplementation((async request => ({ items: request.method === 'content.owned-list' ? items : [] })) as typeof rpcClient.call)
  const wrapper = mount(Cloud, { global: { plugins: [createPinia()] } })
  await flushPromises()
  const select = async (label: string) => { await wrapper.findAll('button').find(button => button.text() === label)!.trigger('click') }
  await select('Photos & Video')
  expect(wrapper.text()).toContain('photo.jpg')
  expect(wrapper.text()).toContain('movie.mp4')
  expect(wrapper.text()).not.toContain('song.mp3')
  expect(wrapper.text()).not.toMatch(/[🎬🖼🎵📄]/u)
  await select('Music')
  expect(wrapper.text()).toContain('song.mp3')
  expect(wrapper.text()).not.toContain('photo.jpg')
  await select('Documents')
  expect(wrapper.text()).toContain('No purchased files in this category.')
  await select('All')
  expect(wrapper.text()).toContain('movie.mp4')
  wrapper.unmount()
  routeFixture.query = {}
})
