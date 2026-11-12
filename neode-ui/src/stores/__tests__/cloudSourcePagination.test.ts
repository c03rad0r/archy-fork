import { describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { cloudSources } from '@/api/cloud-sources'
import { sourceRoot } from '@/api/source-files'
import { useCloudStore } from '../cloud'
import { useCloudSourcesStore } from '../cloudSources'

vi.mock('@/api/cloud-sources', () => ({ cloudSources: { list: vi.fn(), browse: vi.fn() } }))

describe('connected app folder pagination', () => {
  it('shows completed pages and retains them if a later page fails', async () => {
    setActivePinia(createPinia())
    const id = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb'
    const identity = { connection_id: id, kind: 'immich' as const, installation: 'test', account_id: 'owner' }
    vi.mocked(cloudSources.list).mockResolvedValue({ sources: [{ connection_id: id, identity, error: null }] })
    let releaseSecond!: () => void
    const second = new Promise<never>((_, reject) => { releaseSecond = () => reject(new Error('Page 2 failed')) })
    vi.mocked(cloudSources.browse).mockImplementation(async (_id, _folder, page) => {
      if (page === 2) return second
      return { items: [{ source: identity, upstream_id: 'asset-1', locator: ['asset-1'], name: 'photo.jpg', mime_type: 'image/jpeg', size: 10, revision: 'v1', directory: false, preview: true, download: true }], next_page: 2 }
    })
    const store = useCloudStore()
    const pending = store.navigate(sourceRoot(id))
    await vi.waitFor(() => expect(store.items.map(x => x.name)).toEqual(['photo.jpg']))
    expect(store.loading).toBe(false)
    releaseSecond()
    await pending
    expect(store.items.map(x => x.name)).toEqual(['photo.jpg'])
    expect(store.error).toBeNull()
  })
  it('uses an already indexed Immich asset when the direct root browse fails', async () => {
    setActivePinia(createPinia())
    const id = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb'
    const identity = { connection_id: id, kind: 'immich' as const, installation: 'test', account_id: 'owner' }
    vi.mocked(cloudSources.list).mockResolvedValue({ sources: [{ connection_id: id, identity, error: null }] })
    const indexed = { source: identity, upstream_id: 'asset-1', locator: ['asset-1'], name: 'saved.jpg', mime_type: 'image/jpeg', size: 10, revision: 'v1', directory: false, preview: true, download: true }
    vi.mocked(cloudSources.browse).mockRejectedValue(new Error('Browse unavailable'))
    const sourceStore = useCloudSourcesStore()
    await sourceStore.ensureLoaded()
    sourceStore.filesBySource[id] = [indexed]
    const store = useCloudStore()
    await store.navigate(sourceRoot(id))
    expect(store.items.map(x => x.name)).toEqual(['saved.jpg'])
    expect(store.error).toBeNull()
  })
})
