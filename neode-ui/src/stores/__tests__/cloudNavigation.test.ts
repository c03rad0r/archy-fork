import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { flushPromises } from '@vue/test-utils'
import { useCloudStore } from '../cloud'
import { cloudSources, type SourceItem, type SourcePage } from '@/api/cloud-sources'
import { fileBrowserClient } from '@/api/filebrowser-client'

vi.mock('@/api/cloud-sources', () => ({ cloudSources: { browse: vi.fn() } }))
vi.mock('@/api/filebrowser-client', () => ({ fileBrowserClient: { listDirectory: vi.fn() } }))
vi.mock('../cloudSources', () => ({
  sourceAppName: () => 'Nextcloud',
  useCloudSourcesStore: () => ({ sources: [{ connection_id: 'source' }], ensureLoaded: async () => {}, register: vi.fn() }),
}))
const item = (name: string): SourceItem => ({
  source: { connection_id: 'source', kind: 'nextcloud', installation: 'app', account_id: 'user' },
  upstream_id: name, locator: [name], name, mime_type: 'text/plain', size: 1,
  revision: 'one', directory: false, preview: false, download: true,
})
function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>(r => { resolve = r })
  return { promise, resolve }
}
describe('Cloud folder loading', () => {
  beforeEach(() => { setActivePinia(createPinia()); vi.resetAllMocks() })
  it('shows the first page before later pages arrive and preserves the revision', async () => {
    const next = deferred<SourcePage>()
    vi.mocked(cloudSources.browse)
      .mockResolvedValueOnce({ items: [item('first')], next_page: 2, listing_revision: 'stable' })
      .mockReturnValueOnce(next.promise)
    const store = useCloudStore()
    const job = store.navigate('/@sources/source')
    await flushPromises()
    expect(store.items.map(i => i.name)).toEqual(['first'])
    expect(store.loading).toBe(false)
    expect(cloudSources.browse).toHaveBeenLastCalledWith('source', [], 2, expect.any(AbortSignal), 'stable')
    next.resolve({ items: [item('second')], next_page: null, listing_revision: 'stable' })
    await job
    expect(store.items.map(i => i.name)).toEqual(['first', 'second'])
    expect(store.loading).toBe(false)
  })
  it('aborts the previous folder request and ignores a late response', async () => {
    const pending = deferred<SourcePage>()
    vi.mocked(cloudSources.browse).mockReturnValueOnce(pending.promise)
    vi.mocked(fileBrowserClient.listDirectory).mockResolvedValue([])
    const store = useCloudStore()
    store.authenticated = true
    const old = store.navigate('/@sources/source')
    await flushPromises()
    const signal = vi.mocked(cloudSources.browse).mock.calls[0]![3]!
    await store.navigate('/Documents')
    expect(signal.aborted).toBe(true)
    pending.resolve({ items: [item('late')], next_page: 2 })
    await old
    expect(store.currentPath).toBe('/Documents')
    expect(store.items).toEqual([])
    expect(cloudSources.browse).toHaveBeenCalledTimes(1)
  })
  it('discards partial results if the folder revision changes between pages', async () => {
    vi.mocked(cloudSources.browse)
      .mockResolvedValueOnce({ items: [item('first')], next_page: 2, listing_revision: 'old' })
      .mockResolvedValueOnce({ items: [item('second')], next_page: null, listing_revision: 'new' })
    const store = useCloudStore()
    await store.navigate('/@sources/source')
    expect(store.items).toEqual([])
    expect(store.error).toContain('folder changed')
  })
})
