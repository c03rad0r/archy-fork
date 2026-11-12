import { computed, ref } from 'vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import type { SourceItem } from '@/api/cloud-sources'
import type { OwnedItemLike } from './usePaidItemViewer'

export type RecentFile = { key: string; item: FileBrowserItem; activity: 'opened' | 'downloaded' | 'received'; at: number; owned?: OwnedItemLike }
const STORAGE_KEY = 'archy.cloud.recent-files.v2'
const LEGACY_SESSION_KEY = 'archy.cloud.recent-files.v1'
const MAX_STORED_BYTES = 64 * 1024
const MAX_LOCATOR_CHARS = 8192
const object = (value: unknown): Record<string, unknown> | null => value !== null && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : null
const text = (value: unknown, max: number): value is string => typeof value === 'string' && value.length <= max && !/[\u0000-\u001f\u007f]/.test(value)
const count = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0
const safePath = (value: unknown): value is string => text(value, 4096) && value.startsWith('/') && !value.startsWith('//')
  && !/[?#]/.test(value) && !value.startsWith('/api/') && !value.includes('/../') && !value.endsWith('/..')

function safeSource(value: unknown): SourceItem | null {
  const row = object(value), identity = object(row?.source)
  if (!row || !identity || !text(identity.connection_id, 256) || !text(identity.installation, 512)
    || !text(identity.account_id, 256) || !['immich', 'nextcloud'].includes(String(identity.kind))
    || !text(row.upstream_id, 2048) || !text(row.name, 512) || !text(row.revision, 512)
    || !(row.mime_type === null || text(row.mime_type, 128))
    || !(row.size === null || count(row.size)) || typeof row.directory !== 'boolean'
    || typeof row.preview !== 'boolean' || typeof row.download !== 'boolean'
    || !(row.locator === null || Array.isArray(row.locator) && row.locator.length <= 64
      && row.locator.every((segment: unknown) => text(segment, 1024))
      && row.locator.reduce((total: number, segment: string) => total + segment.length, 0) <= MAX_LOCATOR_CHARS)
    || !(row.preview_kind === undefined || row.preview_kind === null || row.preview_kind === 'image' || row.preview_kind === 'video')
    || !(row.deletable === undefined || typeof row.deletable === 'boolean')) return null
  return {
    source: { connection_id: identity.connection_id, kind: identity.kind as 'immich' | 'nextcloud', installation: identity.installation, account_id: identity.account_id },
    upstream_id: row.upstream_id, locator: row.locator as string[] | null, name: row.name,
    mime_type: row.mime_type as string | null, size: row.size as number | null, revision: row.revision,
    directory: row.directory, preview: row.preview, download: row.download,
    ...(row.preview_kind !== undefined ? { preview_kind: row.preview_kind as 'image' | 'video' | null } : {}),
    ...(row.deletable !== undefined ? { deletable: row.deletable as boolean } : {}),
  }
}

function safeItem(value: unknown): FileBrowserItem | null {
  const row = object(value)
  if (!row || !safePath(row.path) || !text(row.name, 512) || !text(row.modified, 128)
    || !text(row.type, 128) || !text(row.extension, 32) || !count(row.size) || row.isDir !== false) return null
  const source = row.source === undefined ? undefined : safeSource(row.source)
  if (row.source !== undefined && !source || row.path.startsWith('/@sources/') && !source) return null
  return { name: row.name, path: row.path, size: row.size, modified: row.modified, isDir: false,
    type: row.type, extension: row.extension, ...(source ? { source } : {}) }
}

function safeOwned(value: unknown): OwnedItemLike | null {
  const row = object(value)
  if (!row || !text(row.onion, 256) || !text(row.content_id, 256) || !text(row.filename, 512)
    || !text(row.mime_type, 128) || !count(row.size_bytes)) return null
  return { onion: row.onion, content_id: row.content_id, filename: row.filename,
    mime_type: row.mime_type, size_bytes: row.size_bytes }
}

function ownedEntry(value: unknown, activity: RecentFile['activity'], at: number): RecentFile | null {
  const owned = safeOwned(value)
  if (!owned) return null
  const name = owned.filename.split('/').pop() || owned.filename
  const key = 'owned:' + JSON.stringify([owned.onion, owned.content_id])
  return { key, owned, item: { name, path: key, isDir: false, type: owned.mime_type,
    extension: name.split('.').pop() || '', size: owned.size_bytes, modified: '' }, activity, at }
}

function safeEntry(value: unknown): RecentFile | null {
  const row = object(value)
  if (!row || !['opened', 'downloaded', 'received'].includes(String(row.activity)) || !count(row.at)) return null
  const activity = row.activity as RecentFile['activity']
  if (row.owned !== undefined) return ownedEntry(row.owned, activity, row.at)
  const item = safeItem(row.item)
  return item ? { key: 'file:' + item.path, item, activity, at: row.at } : null
}

function read(): RecentFile[] {
  try {
    // Rebuild bounded descriptors before moving an old session list into
    // persistent storage; runtime connector objects never enter localStorage.
    const saved = localStorage.getItem(STORAGE_KEY)
    const legacy = saved === null ? sessionStorage.getItem(LEGACY_SESSION_KEY) : null
    const raw = saved ?? legacy ?? '[]'
    const data: unknown = raw.length <= MAX_STORED_BYTES ? JSON.parse(raw) : []
    const recent = Array.isArray(data) ? data.map(safeEntry).filter((x): x is RecentFile => x !== null).slice(0, 3) : []
    while (recent.length > 0 && JSON.stringify(recent).length > MAX_STORED_BYTES) recent.pop()
    const clean = JSON.stringify(recent)
    if (legacy !== null || saved !== null && saved !== clean) {
      try { localStorage.setItem(STORAGE_KEY, clean); sessionStorage.removeItem(LEGACY_SESSION_KEY) } catch { /* optional storage */ }
    }
    return recent
  } catch {
    try { localStorage.removeItem(STORAGE_KEY) } catch { /* optional storage */ }
    return []
  }
}
const entries = ref<RecentFile[]>(read())
export const recentFiles = computed(() => entries.value)
function save() {
  while (entries.value.length > 0 && JSON.stringify(entries.value).length > MAX_STORED_BYTES) entries.value.pop()
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify(entries.value)) } catch { /* optional storage */ }
}
function remember(entry: RecentFile) {
  entries.value = [entry, ...entries.value.filter(x => x.key !== entry.key)].slice(0, 3)
  save()
}
export function rememberRecentFile(item: FileBrowserItem, activity: RecentFile['activity'] = 'opened') {
  const copy = safeItem(item)
  if (copy) remember({ key: 'file:' + copy.path, item: copy, activity, at: Date.now() })
}
export function rememberReceivedFile(file: OwnedItemLike, activity: RecentFile['activity'] = 'received') {
  const entry = ownedEntry(file, activity, Date.now())
  if (entry) remember(entry)
}
export function clearRecentFiles() {
  entries.value = []
  try { localStorage.removeItem(STORAGE_KEY) } catch { /* optional storage */ }
  try { sessionStorage.removeItem(LEGACY_SESSION_KEY) } catch { /* optional storage */ }
}
