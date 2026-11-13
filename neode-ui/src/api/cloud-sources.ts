import { rpcClient } from './rpc-client'

export type SourceKind = 'immich' | 'nextcloud'
export interface SourceIdentity { connection_id: string; kind: SourceKind; installation: string; account_id: string }
export interface SourceSetupIssue { kind: SourceKind; connection_id?: string; message: string }
export interface ConfiguredSource { connection_id: string; identity: SourceIdentity | null; error: string | null }
export interface SourceItem {
  source: SourceIdentity; upstream_id: string; locator: string[] | null; name: string
  mime_type: string | null; preview_kind?: 'image' | 'video' | null; size: number | null; revision: string; directory: boolean; preview: boolean; download: boolean; deletable?: boolean
}
export interface SourceAlbum { id: string; name: string }
export interface SourcePage { items: SourceItem[]; upload?: boolean; next_page: number | null; listing_revision?: string | null; albums?: SourceAlbum[] | null }
export type SourceCredential = { kind: 'immich'; key: string } | { kind: 'nextcloud'; login: string; password: string }
function call<T>(method: string, params?: Record<string, unknown>, signal?: AbortSignal) {
  return rpcClient.call<T>({ method, params, signal, timeout: 40000, maxRetries: 1 })
}
export const cloudSources = {
  list: (signal?: AbortSignal) => rpcClient.call<{ sources: ConfiguredSource[]; setup_issues?: SourceSetupIssue[] }>({ method: 'cloud.sources.discover', signal, timeout: 120000, maxRetries: 1 }),
  discover: (kind: SourceKind, signal?: AbortSignal) => rpcClient.call<{ sources: ConfiguredSource[]; setup_issues?: SourceSetupIssue[] }>({ method: 'cloud.sources.discover', params: { kind }, signal, timeout: 120000, maxRetries: 1 }),
  connect: (credential: SourceCredential, signal?: AbortSignal) => call<{ source: SourceIdentity }>('cloud.sources.connect', { credential }, signal),
  browse: (connection_id: string, folder: string[], page: number, signal?: AbortSignal, listing_revision?: string, album_id?: string) => call<SourcePage>('cloud.sources.browse', { connection_id, folder, page, ...(listing_revision ? { listing_revision } : {}), ...(album_id ? { album_id } : {}) }, signal),
  disconnect: (connection_id: string, signal?: AbortSignal) => call('cloud.sources.disconnect', { connection_id }, signal),
  delete: (item: SourceItem) => call('cloud.sources.delete', { connection_id: item.source.connection_id, upstream_id: item.upstream_id, revision: item.revision, locator: item.locator }),
  upload: (path: string, file: File, signal?: AbortSignal, progress?: (sent: number) => void): Promise<void> => {
    const [, , id, ...folder] = path.split('/')
    const metadata = JSON.stringify({ connection_id: decodeURIComponent(id!), folder: folder.map(decodeURIComponent), name: file.name }).replace(/[\u007f-\uffff]/g, c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'))
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest()
      const abort = () => { xhr.abort(); reject(new DOMException('Upload cancelled; refresh to check whether it finished.', 'AbortError')) }
      if (signal?.aborted) { abort(); return }
      xhr.open('PUT', '/api/blob/cloud-source-upload'); xhr.withCredentials = true
      xhr.setRequestHeader('x-cloud-upload', metadata)
      const csrf = document.cookie.match(/(?:^|;\s*)csrf_token=([^;]+)/)?.[1] ?? document.querySelector('meta[name="csrf-token"]')?.getAttribute('content')
      if (csrf) xhr.setRequestHeader('x-csrf-token', csrf)
      xhr.upload.onprogress = event => progress?.(event.loaded)
      xhr.onload = () => xhr.status >= 200 && xhr.status < 300 ? resolve() : reject(new Error(xhr.responseText || 'Upload failed; refresh before retrying.'))
      xhr.onerror = () => reject(new Error('Connection lost. Refresh this folder to check whether the upload finished.'))
      xhr.onloadend = () => signal?.removeEventListener('abort', abort)
      signal?.addEventListener('abort', abort, { once: true })
      xhr.send(file)
    })
  },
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
