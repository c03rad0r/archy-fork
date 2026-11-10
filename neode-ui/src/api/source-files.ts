import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex, utf8ToBytes } from '@noble/hashes/utils.js'
import type { FileBrowserItem } from './filebrowser-client'
import type { SourceItem } from './cloud-sources'
export const sourceRoot = (id: string) => `/@sources/${encodeURIComponent(id)}`
export function sourceFile(item: SourceItem): FileBrowserItem {
  const path = sourceRoot(item.source.connection_id) + '/' + (item.locator ?? [item.upstream_id]).map(encodeURIComponent).join('/')
  return { name: item.name, path, size: item.size ?? 0, modified: '', isDir: item.directory, type: item.mime_type ?? '', extension: item.name.split('.').pop()?.toLowerCase() ?? '', source: item }
}
export const sourceSharePath = (item: SourceItem) => `Connected/${encodeURIComponent(item.source.connection_id)}/${bytesToHex(sha256(utf8ToBytes(item.upstream_id + '\0' + item.revision)))}/${item.name.replace(/[\\/\x00-\x1f]/g, '_').replace(/\.{2,}/g, '_').replace(/^\./, '_').slice(0, 100) || 'file'}`
