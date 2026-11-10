import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { defineComponent, h, ref } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import FileCard from '../FileCard.vue'
import FileCardGrid from '../FileCardGrid.vue'
import MediaLightbox from '../MediaLightbox.vue'
import { useCloudStore } from '@/stores/cloud'
import { fileBrowserClient } from '@/api/filebrowser-client'

vi.mock('@/composables/useAudioPlayer', () => ({ useAudioPlayer: () => ({ playing: { value: false }, currentSrc: { value: '' } }) }))
const wrappers: ReturnType<typeof mount>[] = []
const fetchMock = vi.fn()
let saved: { name: string; blob: Blob }[]
let blobs: Map<string, Blob>
const item = (path = '/folder/report.pdf') => ({ name: path.split('/').pop()!, path, isDir: false, type: 'file' as const, size: 5, extension: path.split('.').pop()!, modified: '2026-10-25' })
const bytes = new Uint8Array([0, 255, 13, 10, 128])
const readBytes = (blob: Blob) => new Promise<number[]>((resolve, reject) => { const reader = new FileReader(); reader.onload = () => resolve(Array.from(new Uint8Array(reader.result as ArrayBuffer))); reader.onerror = reject; reader.readAsArrayBuffer(blob) })
const button = (text: string) => Array.from(document.querySelectorAll<HTMLButtonElement>('.file-actions-panel button')).find(b => b.textContent === text)!
async function start(kind: string) {
 const pinia = createPinia(); setActivePinia(pinia)
 const store = useCloudStore()
 const card = kind.startsWith('list') ? FileCard : FileCardGrid
 const DocumentHarness = defineComponent({ setup() {
  const selected = ref<number | null>(null)
  const documents = [item(), item('/other/report.pdf')]
  return () => h('div', [
   h(card, { item: documents[0]!, onPreview: (path: string) => { selected.value = documents.findIndex(file => file.path === path) } }),
   selected.value !== null ? h(MediaLightbox, { items: documents, startIndex: selected.value, show: true,
    fetchBlobUrl: store.fetchBlobUrl, downloadFile: store.downloadFile, onClose: () => { selected.value = null } }) : null,
  ])
 } })
 const options = { global: { plugins: [pinia] }, attachTo: document.body }
 const w = kind === 'viewer'
  ? mount(MediaLightbox, { ...options, props: { items: [item('/folder/photo.jpg'), item('/other/photo.jpg')], startIndex: 0, show: true, fetchBlobUrl: async () => 'blob:preview', downloadFile: store.downloadFile } })
  : kind.endsWith('document') ? mount(DocumentHarness, options) : mount(card, { ...options, props: { item: item() } })
 wrappers.push(w); await flushPromises()
 if (kind.endsWith('document')) {
  const cardView = w.findComponent(card)
  await cardView.get('.cloud-file-primary').trigger('click'); await flushPromises()
  expect(cardView.emitted('preview')).toEqual([['/folder/report.pdf']])
  expect(cardView.emitted('navigate')).toBeUndefined()
  expect(document.querySelector('[role="dialog"][aria-label="File viewer"]')).not.toBeNull()
  expect(document.querySelector('.lightbox-file-name')?.textContent).toBe('report.pdf')
  expect(document.querySelector('iframe, object, embed, a[href]')).toBeNull()
  expect(fetchMock).not.toHaveBeenCalled()
  expect(saved).toHaveLength(0)
  ;(document.querySelector('.lightbox-file-details button') as HTMLButtonElement).click(); await flushPromises()
 }
 else { (document.querySelector('.file-actions-trigger') as HTMLButtonElement).click(); await flushPromises(); button('Download').click(); await flushPromises() }
 return w
}
beforeEach(() => {
 saved = []; blobs = new Map(); fetchMock.mockReset(); vi.stubGlobal('fetch', fetchMock)
 ;(fileBrowserClient as any)._authenticated = true
 document.cookie = 'auth=synthetic-download-token'
 vi.stubGlobal('URL', class extends URL {
  static createObjectURL = vi.fn((blob: Blob) => { const url = `blob:save-${blobs.size}`; blobs.set(url, blob); return url })
  static revokeObjectURL = vi.fn()
 })
 vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) { saved.push({ name: this.download, blob: blobs.get(this.href)! }) })
})
afterEach(() => { wrappers.splice(0).forEach(w => w.unmount()); document.body.innerHTML = ''; vi.restoreAllMocks(); vi.unstubAllGlobals() })
describe('production download chain: mounted UI to real store/client', () => {
 for (const kind of ['list-document', 'grid-document', 'list-menu', 'grid-menu', 'viewer']) {
  it(`${kind} saves exactly the response bytes through authenticated fetch`, async () => {
   fetchMock.mockResolvedValue({ ok: true, status: 200, redirected: false, blob: async () => new Blob([bytes]) })
   const originalUrl = window.location.href
   const openWindow = vi.spyOn(window, 'open').mockReturnValue(null)
   await start(kind)
   expect(saved).toHaveLength(1)
   expect(await readBytes(saved[0]!.blob)).toEqual(Array.from(bytes))
   expect(saved[0]!.name).toBe(kind === 'viewer' ? 'photo.jpg' : 'report.pdf')
   expect(fetchMock).toHaveBeenCalledWith(expect.stringContaining('/api/raw/folder/'), expect.objectContaining({ redirect: 'error', signal: expect.any(AbortSignal), headers: { 'X-Auth': 'synthetic-download-token' } }))
   expect(fetchMock).toHaveBeenCalledTimes(1)
   expect(document.querySelector('a[download]')).toBeNull()
   expect(openWindow).not.toHaveBeenCalled(); expect(window.location.href).toBe(originalUrl)
  })
 }
 for (const kind of ['list-document', 'grid-document', 'list-menu', 'grid-menu', 'viewer']) {
  it(`${kind} replacement with the same filename cancels the real body and prevents a late save`, async () => {
   let finish!: (b: Blob) => void
   fetchMock.mockResolvedValue({ ok: true, status: 200, redirected: false, blob: () => new Promise<Blob>(r => { finish = r }) })
   const w = await start(kind)
   const signal = fetchMock.mock.calls[0]![1].signal as AbortSignal
   if (kind === 'viewer' || kind.endsWith('document')) { (document.querySelector('[aria-label="Next file"]') as HTMLButtonElement).click(); await flushPromises() }
   else { await w.setProps({ item: item('/other/report.pdf') }); await flushPromises() }
   expect(signal.aborted).toBe(true)
   finish(new Blob([bytes])); await flushPromises()
   expect(saved).toHaveLength(0)
   expect(URL.createObjectURL).not.toHaveBeenCalled()
  })
 }
 for (const response of [{ ok: true, status: 200, redirected: true }, { ok: false, status: 502, redirected: false }]) {
  it(`refuses HTML error response ${response.status}/${response.redirected} without creating a saved file`, async () => {
   const body = vi.fn(async () => new Blob(['<html>Login or gateway failure</html>'], { type: 'text/html' }))
   fetchMock.mockResolvedValue({ ...response, blob: body })
   await start('list-menu')
   expect(saved).toHaveLength(0); expect(body).not.toHaveBeenCalled()
   expect(document.querySelector('[role=alert]')).not.toBeNull()
  })
 }
 it('keeps genuine HTML downloadable byte-for-byte', async () => {
  const html = '<!doctype html><title>Login example — genuine document</title>'
  const source = new Blob([html], { type: 'text/html' })
  fetchMock.mockResolvedValue({ ok: true, status: 200, redirected: false, blob: async () => source })
  await start('list-menu')
  expect(saved).toHaveLength(1)
  expect(await readBytes(saved[0]!.blob)).toEqual(await readBytes(source))
 })
})
