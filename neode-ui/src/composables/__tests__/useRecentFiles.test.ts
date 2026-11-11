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
})
