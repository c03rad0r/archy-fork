import { afterEach, describe, expect, it, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { defineComponent, h, ref } from 'vue'
import FileActionsMenu from '../FileActionsMenu.vue'
import FileCard from '../FileCard.vue'
import FileCardGrid from '../FileCardGrid.vue'
import MediaLightbox from '../MediaLightbox.vue'
const { downloadFile } = vi.hoisted(() => ({ downloadFile: vi.fn<(path: string, signal: AbortSignal) => Promise<void>>() }))
vi.mock('@/stores/cloud', () => ({ useCloudStore: () => ({ downloadUrl: (p: string) => '/download' + p, downloadFile }) }))
vi.mock('@/composables/useAudioPlayer', () => ({ useAudioPlayer: () => ({ playing: { value: false }, currentSrc: { value: '' } }) }))
const wrappers: ReturnType<typeof mount>[] = []
function render(component: any, props: any) { const w = mount(component, { props, attachTo: document.body }); wrappers.push(w); return w }
afterEach(() => { wrappers.forEach(w => w.unmount()); wrappers.length = 0; document.body.innerHTML = ''; downloadFile.mockReset(); vi.restoreAllMocks() })
async function openMenu() { (document.querySelector('.file-actions-trigger') as HTMLButtonElement).click(); await flushPromises() }
function action(text: string) { return Array.from(document.querySelectorAll('.file-actions-panel button')).find(e => e.textContent === text) as HTMLButtonElement }
describe('authenticated download wiring', () => {
 it('forwards the exact cancellation signal through the real cloud store', async () => {
  const { createPinia } = await import('pinia')
  const { useCloudStore } = await vi.importActual<typeof import('@/stores/cloud')>('@/stores/cloud')
  const { fileBrowserClient } = await import('@/api/filebrowser-client')
  const save = vi.spyOn(fileBrowserClient, 'downloadFile').mockRejectedValue(new DOMException('Cancelled', 'AbortError'))
  const controller = new AbortController()
  try {
   await expect(useCloudStore(createPinia()).downloadFile('/report.pdf', controller.signal)).rejects.toMatchObject({ name: 'AbortError' })
   expect(save).toHaveBeenCalledExactlyOnceWith('/report.pdf', controller.signal)
  } finally { save.mockRestore() }
 })
 for (const view of ['Cloud', 'CloudFolder']) {
  it(`${view} binds own-file viewer saves to the authenticated store action`, async () => {
   const source = view === 'Cloud' ? (await import('@/views/Cloud.vue?raw')).default : (await import('@/views/CloudFolder.vue?raw')).default
   expect(source).toContain(':download-file="cloudStore.downloadFile"')
   expect(source).not.toContain(':download-url="cloudStore.downloadUrl"')
  })
 }
})

describe('visible file actions', () => {
 for (const card of [FileCard, FileCardGrid]) {
  it(`${card.__name} keeps its whole action column separate from playback`, async () => {
   const item = { name: 'song.mp3', path: '/song.mp3', extension: 'mp3', isDir: false, size: 123, modified: '2026-11-10' }
   const w = render(card, { item })
   await w.find('.cloud-card-action-zone').trigger('click')
   expect(w.emitted('play')).toBeUndefined()
   await w.find('.file-actions-trigger').trigger('click'); await flushPromises()
   expect(document.querySelector('.file-actions-panel')).toBeTruthy()
   expect(w.emitted('play')).toBeUndefined()
   action('Close menu').click(); await flushPromises()
   await w.find('.cloud-file-primary').trigger('click')
   expect(w.emitted('play')).toEqual([['/song.mp3', 'song.mp3']])
  })
 }

 for (const card of [FileCard, FileCardGrid]) {
  it(`${card.__name} document modal explicitly starts a cancellable authenticated download without navigation`, async () => {
   let signal!: AbortSignal
   downloadFile.mockImplementation((_path, s) => { signal = s; return new Promise<void>((_resolve, reject) => s.addEventListener('abort', () => reject(new DOMException('Cancelled', 'AbortError')))) })
   const item = { name: 'report.pdf', path: '/report.pdf', extension: 'pdf', type: 'file' as const, isDir: false, size: 123, modified: '2026-10-05' }
   const fetchBlobUrl = vi.fn(async () => 'blob:unexpected-document-preview')
   const openWindow = vi.spyOn(window, 'open').mockReturnValue(null)
   const originalUrl = window.location.href
   const Harness = defineComponent({ setup() {
    const show = ref(false)
    return () => h('div', [
     h(card, { item, onPreview: () => { show.value = true } }),
     show.value ? h(MediaLightbox, { items: [item], startIndex: 0, show: true, fetchBlobUrl,
      downloadFile: (path: string, signal?: AbortSignal) => downloadFile(path, signal!), onClose: () => { show.value = false } }) : null,
    ])
   } })
   const w = render(Harness, {}).findComponent(card)
   await w.get('.cloud-file-primary').trigger('click'); await flushPromises()
   expect(w.emitted('preview')).toEqual([['/report.pdf']])
   expect(document.querySelector('[role="dialog"][aria-label="File viewer"]')).not.toBeNull()
   expect(document.querySelector('.lightbox-file-name')?.textContent).toBe('report.pdf')
   expect(fetchBlobUrl).not.toHaveBeenCalled()
   expect(downloadFile).not.toHaveBeenCalled()
   expect(document.querySelector('iframe, object, embed')).toBeNull()
   ;(document.querySelector('.lightbox-file-details button') as HTMLButtonElement).click(); await flushPromises()
   expect(downloadFile).toHaveBeenCalledExactlyOnceWith('/report.pdf', expect.any(AbortSignal))
   expect(document.querySelector('.file-actions-panel a')).toBeNull()
   expect(signal.aborted).toBe(false)
   action('Cancel download').click(); await flushPromises()
   expect(signal.aborted).toBe(true)
   expect(action('Download')).toBeTruthy()
   expect(document.querySelector('[role=alert]')).toBeNull()
   expect(document.querySelector('[role="dialog"][aria-label="File viewer"]')).not.toBeNull()
   expect(w.emitted('preview')).toEqual([['/report.pdf']]); expect(w.emitted('navigate')).toBeUndefined()
   expect(openWindow).not.toHaveBeenCalled(); expect(window.location.href).toBe(originalUrl)
  })
  it(`${card.__name} menu never opens a file and forwards share/delete correctly`, async () => {
   const item = { name: 'photo.jpg', path: '/photo.jpg', extension: 'jpg', isDir: false, size: 123, modified: '2026-10-05' }
   const w = render(card, { item }); await openMenu()
   expect(w.emitted('preview')).toBeUndefined()
   expect(document.querySelector('.file-actions-panel a')).toBeNull()
   expect(action('Download')).toBeTruthy()
   action('Share with peers').click(); await flushPromises()
   expect(w.emitted('share')).toEqual([['/photo.jpg', 'photo.jpg', false]])
   expect(w.emitted('preview')).toBeUndefined()
   await openMenu(); action('Delete…').click(); await flushPromises()
   expect(w.emitted('delete')).toBeUndefined()
   action('Keep file').click(); await flushPromises()
   expect(w.emitted('delete')).toBeUndefined()
   action('Delete…').click(); await flushPromises(); action('Delete file').click(); await flushPromises()
   expect(w.emitted('delete')).toEqual([['/photo.jpg']])
   expect(w.emitted('preview')).toBeUndefined()
  })
 }
 it('uses guarded download instead of a raw link and cancels its real signal', async () => {
  let signal!: AbortSignal
  const download = vi.fn((s: AbortSignal) => { signal = s; return new Promise<void>((_resolve, reject) => s.addEventListener('abort', () => reject(new DOMException('Cancelled', 'AbortError')))) })
  render(FileActionsMenu, { name: 'photo.jpg', downloadHref: '/unsafe', download }); await openMenu()
  expect(document.querySelector('.file-actions-panel a')).toBeNull()
  action('Download').click(); await flushPromises()
  expect(download).toHaveBeenCalledTimes(1); expect(signal.aborted).toBe(false)
  action('Cancel download').click(); await flushPromises()
  expect(signal.aborted).toBe(true); expect(action('Download')).toBeTruthy()
  expect(document.querySelector('[role=alert]')).toBeNull()
 })
 it('shows a failed authenticated download without navigating or silently closing', async () => {
  render(FileActionsMenu, { name: 'photo.jpg', download: vi.fn().mockRejectedValue(new Error('Authentication required')) }); await openMenu()
  action('Download').click(); await flushPromises()
  expect(document.querySelector('[role=alert]')?.textContent).toBe('Authentication required')
  expect(action('Download')).toBeTruthy()
 })
 it('aborts a pending download on unmount', async () => {
  let signal!: AbortSignal
  const w = render(FileActionsMenu, { name: 'photo.jpg', download: (s: AbortSignal) => { signal = s; return new Promise<void>(() => {}) } }); await openMenu()
  action('Download').click(); await flushPromises(); w.unmount()
  expect(signal.aborted).toBe(true)
 })
 it('omits actions that the caller cannot offer', async () => {
  render(FileActionsMenu, { name: 'Purchased image.jpg', downloadHref: 'blob:owned' }); await openMenu()
  expect(action('Delete…')).toBeUndefined(); expect(action('Share with peers')).toBeUndefined()
  expect(document.querySelector('.file-actions-panel a')).toBeTruthy()
 })
 it('dismisses on Escape and restores the trigger focus', async () => {
  render(FileActionsMenu, { name: 'file', canShare: true }); await openMenu()
  action('Share with peers').dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', bubbles:true})); await flushPromises()
  expect(document.querySelector('.file-actions-panel')).toBeNull()
  expect(document.activeElement).toBe(document.querySelector('.file-actions-trigger'))
 })
 it('renders inside the fullscreen element so the menu remains reachable', async () => {
  const host = document.createElement('div');document.body.appendChild(host)
  Object.defineProperty(document, 'fullscreenElement', { configurable: true, value: host })
  try { render(FileActionsMenu, {name:'file', canShare:true}); await openMenu();expect(host.querySelector('.file-actions-panel')).toBeTruthy() }
  finally { Object.defineProperty(document, 'fullscreenElement', { configurable:true,value:null }) }
 })
})
