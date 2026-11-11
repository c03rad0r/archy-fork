import { computed, ref } from 'vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import type { OwnedItemLike } from './usePaidItemViewer'

export type RecentFile = { key: string; item: FileBrowserItem; activity: 'opened' | 'downloaded' | 'received'; at: number; owned?: OwnedItemLike }
const STORAGE_KEY = 'archy.cloud.recent-files.v2'
const LEGACY_SESSION_KEY = 'archy.cloud.recent-files.v1'
function read(): RecentFile[] {
  try {
    // Recent files are safe descriptors, not stream handles. Session storage is
    // discarded whenever the contained webview is reopened, so keep them in
    // local storage until the owner explicitly logs out.
    const saved = localStorage.getItem(STORAGE_KEY)
    const legacy = saved === null ? sessionStorage.getItem(LEGACY_SESSION_KEY) : null
    const data: unknown = JSON.parse(saved ?? legacy ?? '[]')
    const recent = Array.isArray(data) ? data.filter(x => x && typeof x.key === 'string' && typeof x.item?.name === 'string' && typeof x.item?.path === 'string' && !x.item.isDir && Number.isFinite(x.at)).slice(0, 3) : []
    if (legacy !== null) {
      try { localStorage.setItem(STORAGE_KEY, JSON.stringify(recent)); sessionStorage.removeItem(LEGACY_SESSION_KEY) } catch { /* optional storage */ }
    }
    return recent
  } catch { return [] }
}
const entries = ref<RecentFile[]>(read())
export const recentFiles = computed(() => entries.value)
function save() { try { localStorage.setItem(STORAGE_KEY, JSON.stringify(entries.value)) } catch { /* Optional storage may be disabled. */ } }
function remember(entry: RecentFile) {
  entries.value = [entry, ...entries.value.filter(x => x.key !== entry.key)].slice(0, 3)
  save()
}
export function rememberRecentFile(item: FileBrowserItem, activity: RecentFile['activity'] = 'opened') {
  if (item.isDir || !item.path.startsWith('/') || item.path.startsWith('/api/app-catalog/') || item.path.startsWith('/api/blob/') || item.path.startsWith('/api/rental-playback/')) return
  // Store descriptors only. Temporary stream/blob URLs and credentials never belong here.
  const copy: FileBrowserItem = { name: item.name, path: item.path, size: item.size, modified: item.modified, isDir: false, type: item.type, extension: item.extension, ...(item.source ? { source: item.source } : {}) }
  remember({ key: 'file:' + item.path, item: copy, activity, at: Date.now() })
}
export function rememberReceivedFile(file: OwnedItemLike, activity: RecentFile['activity'] = 'received') {
  const owned = { onion: file.onion, content_id: file.content_id, filename: file.filename, mime_type: file.mime_type, size_bytes: file.size_bytes }
  const name = file.filename.split('/').pop() || file.filename
  const key = 'owned:' + JSON.stringify([file.onion, file.content_id])
  remember({ key, owned, item: { name, path: key, isDir: false, type: file.mime_type, extension: name.split('.').pop() || '', size: file.size_bytes, modified: '' }, activity, at: Date.now() })
}
export function clearRecentFiles() {
  entries.value = []
  try { localStorage.removeItem(STORAGE_KEY) } catch { /* optional storage */ }
  try { sessionStorage.removeItem(LEGACY_SESSION_KEY) } catch { /* optional storage */ }
}
