import { beforeEach, describe, expect, it, vi } from 'vitest'
import { clearRecentFiles, recentFiles, rememberRecentFile, rememberReceivedFile } from '../useRecentFiles'
import type { FileBrowserItem } from '@/api/filebrowser-client'
const file = (name: string): FileBrowserItem => ({ name, path: '/Photos/' + name, extension: 'jpg', type: 'image/jpeg', isDir: false, size: 42, modified: '' })
beforeEach(clearRecentFiles)
describe('recent Cloud files', () => {
  it('keeps the last three distinct files and moves reused files to the front', () => {
    for (const name of ['one.jpg', 'two.jpg', 'three.jpg', 'four.jpg']) rememberRecentFile(file(name))
    expect(recentFiles.value.map(x => x.item.name)).toEqual(['four.jpg', 'three.jpg', 'two.jpg'])
    rememberRecentFile(file('two.jpg'), 'downloaded')
    expect(recentFiles.value.map(x => x.item.name)).toEqual(['two.jpg', 'four.jpg', 'three.jpg'])
    expect(recentFiles.value[0]?.activity).toBe('downloaded')
  })
  it('ignores directories and gallery images', () => {
    rememberRecentFile({ ...file('folder'), isDir: true })
    rememberRecentFile({ ...file('screen.webp'), path: '/api/app-catalog/screenshots/app/screen.webp' })
    rememberRecentFile({ ...file('stream.jpg'), path: '/api/blob/cloud-source/123' })
    expect(recentFiles.value).toHaveLength(0)
  })
  it('retains a received-file descriptor without storing a stream URL or payment metadata', () => {
    rememberReceivedFile({ onion: 'demo-peer', content_id: '42', filename: 'report.pdf', mime_type: 'application/pdf', size_bytes: 55 })
    expect(recentFiles.value[0]?.owned?.content_id).toBe('42')
    expect(recentFiles.value[0]?.activity).toBe('received')
    expect(localStorage.getItem('archy.cloud.recent-files.v2')).not.toMatch(/blob:|data:|token|paid_sats/)
    clearRecentFiles()
    expect(recentFiles.value).toHaveLength(0)
    expect(localStorage.getItem('archy.cloud.recent-files.v2')).toBeNull()
  })
  it('keeps recent files when a contained browser session is replaced', async () => {
    rememberRecentFile(file('kept.jpg'))
    sessionStorage.clear()
    vi.resetModules()
    const reopened = await import('../useRecentFiles')
    expect(reopened.recentFiles.value.map(x => x.item.name)).toEqual(['kept.jpg'])
    reopened.clearRecentFiles()
  })
  it('migrates an existing session list once without losing its entries', async () => {
    rememberRecentFile(file('old.jpg'))
    const old = localStorage.getItem('archy.cloud.recent-files.v2')!
    localStorage.removeItem('archy.cloud.recent-files.v2')
    sessionStorage.setItem('archy.cloud.recent-files.v1', old)
    vi.resetModules()
    const reopened = await import('../useRecentFiles')
    expect(reopened.recentFiles.value.map(x => x.item.name)).toEqual(['old.jpg'])
    expect(localStorage.getItem('archy.cloud.recent-files.v2')).not.toBeNull()
    expect(sessionStorage.getItem('archy.cloud.recent-files.v1')).toBeNull()
    reopened.clearRecentFiles()
  })
  it('persists only bounded connector identity and file descriptors', () => {
    const source = { source: { connection_id: 'connection', kind: 'immich', installation: 'app', account_id: 'owner', password: 'SECRET_PASSWORD' },
      upstream_id: 'asset', locator: ['album'], name: 'photo.jpg', mime_type: 'image/jpeg', size: 42,
      revision: 'v1', directory: false, preview: true, download: true, credential: 'SECRET_TOKEN' }
    rememberRecentFile({ ...file('photo.jpg'), path: '/@sources/connection/photo.jpg', source } as FileBrowserItem)
    const stored = localStorage.getItem('archy.cloud.recent-files.v2')!
    expect(stored).toContain('photo.jpg')
    expect(stored).not.toMatch(/SECRET_|password|credential/)
    expect(recentFiles.value[0]?.item.source?.source.connection_id).toBe('connection')
    rememberRecentFile({ ...file('bad.jpg'), path: '/api/rental-playback/abc?token=SECRET_TOKEN' })
    rememberRecentFile({ ...file('large.jpg'), path: '/@sources/' + 'x'.repeat(5000), source } as FileBrowserItem)
    expect(recentFiles.value).toHaveLength(1)
  })
  it('sanitizes legacy session entries before persisting them', async () => {
    const poisoned = { key: 'file:/Photos/legacy.jpg', item: { ...file('legacy.jpg'), credential: 'SECRET_TOKEN' },
      activity: 'opened', at: Date.now(), password: 'SECRET_PASSWORD' }
    sessionStorage.setItem('archy.cloud.recent-files.v1', JSON.stringify([poisoned]))
    localStorage.removeItem('archy.cloud.recent-files.v2')
    vi.resetModules()
    const reopened = await import('../useRecentFiles')
    expect(reopened.recentFiles.value.map(x => x.item.name)).toEqual(['legacy.jpg'])
    expect(localStorage.getItem('archy.cloud.recent-files.v2')).not.toMatch(/SECRET_|password|credential/)
    reopened.clearRecentFiles()
  })
  it('retains a bounded Nextcloud source descriptor across sessions', async () => {
    const source = { source: { connection_id: 'nextcloud-connection', kind: 'nextcloud', installation: 'app', account_id: 'owner' },
      upstream_id: 'asset', locator: ['folder', 'document.pdf'], name: 'document.pdf', mime_type: 'application/pdf',
      size: 25, revision: 'v1', directory: false, preview: false, download: true }
    rememberRecentFile({ ...file('document.pdf'), path: '/@sources/nextcloud-connection/folder/document.pdf', source } as FileBrowserItem)
    sessionStorage.clear()
    vi.resetModules()
    const reopened = await import('../useRecentFiles')
    expect(reopened.recentFiles.value[0]?.item.source).toEqual(source)
    reopened.clearRecentFiles()
  })
  it('keeps the newest valid connector file after three large locators without exceeding the read cap', async () => {
    const source = { source: { connection_id: 'connection', kind: 'nextcloud', installation: 'app', account_id: 'owner' },
      upstream_id: 'asset', locator: Array.from({ length: 8 }, () => 'p'.repeat(1024)), name: 'document.pdf',
      mime_type: 'application/pdf', size: 25, revision: 'v1', directory: false, preview: false, download: true }
    for (const name of ['one.pdf', 'two.pdf', 'three.pdf'])
      rememberRecentFile({ ...file(name), path: '/@sources/connection/' + name, source } as FileBrowserItem)
    expect(localStorage.getItem('archy.cloud.recent-files.v2')!.length).toBeLessThanOrEqual(64 * 1024)
    vi.resetModules()
    const reopened = await import('../useRecentFiles')
    expect(reopened.recentFiles.value.map(x => x.item.name)).toEqual(['three.pdf', 'two.pdf', 'one.pdf'])
    reopened.clearRecentFiles()
  })
  it('rejects an oversized locator before it can evict an existing recent file', () => {
    rememberRecentFile(file('kept.jpg'))
    const source = { source: { connection_id: 'connection', kind: 'immich', installation: 'app', account_id: 'owner' },
      upstream_id: 'asset', locator: Array.from({ length: 9 }, () => 'p'.repeat(1024)), name: 'bad.jpg',
      mime_type: 'image/jpeg', size: 25, revision: 'v1', directory: false, preview: true, download: true }
    rememberRecentFile({ ...file('bad.jpg'), path: '/@sources/connection/bad.jpg', source } as FileBrowserItem)
    expect(recentFiles.value.map(x => x.item.name)).toEqual(['kept.jpg'])
  })
})
