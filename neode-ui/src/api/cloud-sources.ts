import { rpcClient } from './rpc-client'

export type SourceKind = 'immich' | 'nextcloud'
export interface SourceIdentity { connection_id: string; kind: SourceKind; installation: string; account_id: string }
export interface ConfiguredSource { connection_id: string; identity: SourceIdentity | null; error: string | null }
export interface SourceItem {
  source: SourceIdentity; upstream_id: string; locator: string[] | null; name: string
  mime_type: string | null; preview_kind?: 'image' | 'video' | null; size: number | null; revision: string; directory: boolean; preview: boolean; download: boolean
}
export interface SourceAlbum { id: string; name: string }
export interface SourcePage { items: SourceItem[]; next_page: number | null; listing_revision?: string | null; albums?: SourceAlbum[] | null }
export type SourceCredential = { kind: 'immich'; key: string } | { kind: 'nextcloud'; login: string; password: string }
function call<T>(method: string, params?: Record<string, unknown>, signal?: AbortSignal) {
  return rpcClient.call<T>({ method, params, signal, timeout: 40000, maxRetries: 1 })
}
export const cloudSources = {
  list: (signal?: AbortSignal) => call<{ sources: ConfiguredSource[] }>('cloud.sources.list', undefined, signal),
  connect: (credential: SourceCredential, signal?: AbortSignal) => call<{ source: SourceIdentity }>('cloud.sources.connect', { credential }, signal),
  browse: (connection_id: string, folder: string[], page: number, signal?: AbortSignal, listing_revision?: string, album_id?: string) => call<SourcePage>('cloud.sources.browse', { connection_id, folder, page, ...(listing_revision ? { listing_revision } : {}), ...(album_id ? { album_id } : {}) }, signal),
  disconnect: (connection_id: string, signal?: AbortSignal) => call('cloud.sources.disconnect', { connection_id }, signal),
  async stream(item: SourceItem, download: boolean, signal?: AbortSignal): Promise<string> {
    const { url } = await call<{ url: string }>('cloud.sources.prepare-stream', {
      connection_id: item.source.connection_id, upstream_id: item.upstream_id,
      revision: item.revision, locator: item.locator, download,
    }, signal)
    if (!/^\/api\/blob\/cloud-source\/[a-f0-9-]{36}$/.test(url)) throw new Error('Invalid private source stream')
    return url
  },
  release: (url: string) => call('cloud.sources.release-stream', { handle: url.split('/').pop() }),
}
