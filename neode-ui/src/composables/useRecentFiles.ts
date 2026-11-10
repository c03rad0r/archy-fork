import { computed, ref } from 'vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import type { OwnedItemLike } from './usePaidItemViewer'

export type RecentFile = { key: string; item: FileBrowserItem; activity: 'opened' | 'downloaded' | 'received'; at: number; owned?: OwnedItemLike }
const STORAGE_KEY = 'archy.cloud.recent-files.v1'
function read(): RecentFile[] {
  try {
    const data: unknown = JSON.parse(sessionStorage.getItem(STORAGE_KEY) || '[]')
    return Array.isArray(data) ? data.filter(x => x && typeof x.key === 'string' && typeof x.item?.name === 'string' && typeof x.item?.path === 'string' && !x.item.isDir && Number.isFinite(x.at)).slice(0, 3) : []
  } catch { return [] }
}
const entries = ref<RecentFile[]>(read())
export const recentFiles = computed(() => entries.value)
function save() { try { sessionStorage.setItem(STORAGE_KEY, JSON.stringify(entries.value)) } catch { /* Session storage may be disabled. */ } }
function remember(entry: RecentFile) {
  entries.value = [entry, ...entries.value.filter(x => x.key !== entry.key)].slice(0, 3)
  save()
}
export function rememberRecentFile(item: FileBrowserItem, activity: RecentFile['activity'] = 'opened') {
  if (item.isDir || !item.path.startsWith('/') || item.path.startsWith('/api/app-catalog/')) return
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
export function clearRecentFiles() { entries.value = []; try { sessionStorage.removeItem(STORAGE_KEY) } catch { /* optional storage */ } }
