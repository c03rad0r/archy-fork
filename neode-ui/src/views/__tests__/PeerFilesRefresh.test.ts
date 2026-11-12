import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia } from 'pinia'
import { useResourcesStore } from '@/stores/resources'
import PeerFiles from '../PeerFiles.vue'
import { rpcClient } from '@/api/rpc-client'

vi.mock('vue-router', () => ({
  RouterLink: { template: '<a><slot /></a>' },
  useRoute: () => ({ fullPath: '/dashboard/cloud/peers/peer.onion' }),
  useRouter: () => ({ push: vi.fn() }),
}))

vi.mock('@/api/rpc-client', () => ({
  rpcClient: {
    call: vi.fn(),
    federationListNodes: vi.fn(),
  },
}))

vi.mock('@/composables/useAudioPlayer', () => ({
  useAudioPlayer: () => ({ play: vi.fn() }),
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

function makeCatalogItem() {
  return {
    id: 'file-1',
    filename: 'notes.txt',
    mime_type: 'text/plain',
    size_bytes: 128,
    description: '',
    access: 'free',
  }
}

describe('PeerFiles', () => {
  beforeEach(() => { sessionStorage.clear(); vi.resetAllMocks() })
  it('reuses preview bytes on a quick revisit and revokes each view-owned URL', async () => {
    const pinia = createPinia()
    const image = { ...makeCatalogItem(), mime_type: 'image/png', filename: 'preview.png' }
    vi.mocked(rpcClient.federationListNodes).mockResolvedValue({ nodes: [] } as never)
    vi.mocked(rpcClient.call).mockImplementation((async ({ method }) => {
      if (method === 'content.browse-peer') return { items: [image] }
      if (method === 'content.preview-peer') return { data: 'YWJj', content_type: 'image/png' }
      return { items: [], attempts: [] }
    }) as typeof rpcClient.call)
    const create = vi.spyOn(URL, 'createObjectURL').mockReturnValueOnce('blob:first').mockReturnValueOnce('blob:second')
    const revoke = vi.spyOn(URL, 'revokeObjectURL')
    const mountPage = () => mount(PeerFiles, { props: { peerId: 'peer.onion' }, global: { plugins: [pinia], stubs: { Teleport: true } } })
    const first = mountPage()
    await flushPromises()
    expect(first.find('img').attributes('src')).toBe('blob:first')
    first.unmount()
    expect(revoke).toHaveBeenCalledWith('blob:first')
    const second = mountPage()
    await flushPromises()
    expect(second.find('img').attributes('src')).toBe('blob:second')
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([request]) => request.method === 'content.preview-peer')).toHaveLength(1)
    second.unmount()
    create.mockRestore(); revoke.mockRestore()
  })
  it('reuses a recent Cloud catalog on entry but explicit refresh still fetches', async () => {
    sessionStorage.clear()
    vi.clearAllMocks()
    const pinia = createPinia()
    const resources = useResourcesStore(pinia)
    await resources.refresh('cloud.peer-browse:peer.onion', async () => ({
      items: [makeCatalogItem()], transport: 'fips', latencyMs: 12,
    }), { persist: true })
    vi.mocked(rpcClient.federationListNodes).mockResolvedValue({ nodes: [] } as never)
    vi.mocked(rpcClient.call).mockResolvedValue({ items: [] })
    const wrapper = mount(PeerFiles, {
      props: { peerId: 'peer.onion' },
      global: { plugins: [pinia], stubs: { Teleport: true } },
    })
    await flushPromises()
    expect(wrapper.text()).toContain('notes.txt')
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([r]) => r.method === 'content.browse-peer')).toHaveLength(0)
    await (wrapper.vm as unknown as { loadCatalog: () => Promise<void> }).loadCatalog()
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([r]) => r.method === 'content.browse-peer')).toHaveLength(1)
    wrapper.unmount()
    sessionStorage.clear()
    vi.clearAllMocks()
  })

  it('keeps peer catalog items visible while refresh is pending or fails', async () => {
    vi.mocked(rpcClient.federationListNodes).mockResolvedValue({
      nodes: [{
        did: 'did:key:peer',
        pubkey: 'peer',
        onion: 'peer.onion',
        name: 'Peer',
        trust_level: 'trusted',
      }],
    } as never)
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ items: [makeCatalogItem()] })

    const wrapper = mount(PeerFiles, {
      props: { peerId: 'peer.onion' },
      global: {
        // The shared peer-browse cache lives in the Pinia resources store.
        plugins: [createPinia()],
        stubs: {
          Teleport: true,
        },
      },
    })
    await flushPromises()

    expect(wrapper.text()).toContain('notes.txt')

    const pending = deferred<{ items: [] }>()
    vi.mocked(rpcClient.call).mockReturnValueOnce(pending.promise)

    const refresh = (wrapper.vm as unknown as { loadCatalog: () => Promise<void> }).loadCatalog()
    await wrapper.vm.$nextTick()

    expect(wrapper.text()).toContain('notes.txt')
    expect(wrapper.find('[role="status"]').attributes('aria-label')).toBe('Refreshing peer files')
    expect(wrapper.text()).not.toContain('Connecting via Tor')

    pending.reject(new Error('offline'))
    await refresh
    await flushPromises()

    expect(wrapper.text()).toContain('notes.txt')
    expect(wrapper.text()).toContain('offline')
    expect(wrapper.find('[role="status"]').attributes('aria-label')).toBeUndefined()
  })

  it('opens the full-screen lightbox when a FREE image card is clicked', async () => {
    vi.mocked(rpcClient.federationListNodes).mockResolvedValue({
      nodes: [{
        did: 'did:key:peer',
        pubkey: 'peer',
        onion: 'peer.onion',
        name: 'Peer',
        trust_level: 'trusted',
      }],
    } as never)
    const freeImage = {
      id: 'photo-1',
      filename: 'sunset.jpg',
      mime_type: 'image/jpeg',
      size_bytes: 1024,
      description: '',
      access: 'free',
    }
    vi.mocked(rpcClient.call).mockImplementation((async (req: { method: string }) => {
      if (req.method === 'content.browse-peer') return { items: [freeImage] }
      if (req.method === 'content.owned-list') return { items: [], attempts: [] }
      return {}
    }) as never)

    const wrapper = mount(PeerFiles, {
      props: { peerId: 'peer.onion' },
      global: {
        plugins: [createPinia()],
        stubs: {
          Teleport: true,
        },
      },
    })
    await flushPromises()

    expect(wrapper.text()).toContain('sunset.jpg')

    // The free image card click was previously a no-op (the old ternary fell
    // through to `undefined` for non-playable free items).
    await wrapper.find('.aspect-video').trigger('click')
    await flushPromises()

    const viewerImg = wrapper
      .findAll('img')
      .find(img => (img.attributes('src') || '').includes('/api/peer-content/'))
    expect(viewerImg).toBeTruthy()
    expect(viewerImg!.attributes('src')).toContain('photo-1')
    expect(wrapper.text()).toContain('Free · shared by peer')
  })
})
