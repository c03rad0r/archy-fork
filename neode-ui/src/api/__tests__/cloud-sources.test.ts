import { describe, expect, it, vi } from 'vitest'
import { cloudSources, type SourceItem } from '../cloud-sources'
import { rpcClient } from '../rpc-client'
vi.mock('../rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
describe('private Cloud source client', () => {
  it('does not turn an arbitrary backend URL into a preview or download', async () => {
    const item = { source: { connection_id: 'connection' }, upstream_id: '42', revision: 'revision', locator: null } as SourceItem
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ url: 'https://foreign.example/private' })
    await expect(cloudSources.stream(item, true)).rejects.toThrow('Invalid private source stream')
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ method: 'cloud.sources.prepare-stream', maxRetries: 1, params: { connection_id: 'connection', upstream_id: '42', revision: 'revision', locator: null, download: true } }))
  })
  it('sends an explicit album filter without inventing a folder or publication request', async () => {
    const album = 'eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee'
    vi.mocked(rpcClient.call).mockResolvedValue({ items: [], next_page: null, albums: [] })
    await cloudSources.browse('connection', [], 1, undefined, undefined, album)
    expect(rpcClient.call).toHaveBeenLastCalledWith(expect.objectContaining({ method: 'cloud.sources.browse', params: { connection_id: 'connection', folder: [], page: 1, album_id: album } }))
    await cloudSources.browse('connection', [], 1, undefined, undefined, '')
    expect(rpcClient.call).toHaveBeenLastCalledWith(expect.objectContaining({ params: { connection_id: 'connection', folder: [], page: 1 } }))
  })
  it('sends a Nextcloud revision only for a pinned listing request', async () => {
    const revision = 'a'.repeat(64)
    vi.mocked(rpcClient.call).mockResolvedValue({ items: [], next_page: null, listing_revision: revision })
    await cloudSources.browse('connection', ['Photos'], 2, undefined, revision)
    expect(rpcClient.call).toHaveBeenLastCalledWith(expect.objectContaining({ method: 'cloud.sources.browse', params: { connection_id: 'connection', folder: ['Photos'], page: 2, listing_revision: revision } }))
    await cloudSources.browse('connection', [], 1)
    expect(rpcClient.call).toHaveBeenLastCalledWith(expect.objectContaining({ params: { connection_id: 'connection', folder: [], page: 1 } }))
  })

})
