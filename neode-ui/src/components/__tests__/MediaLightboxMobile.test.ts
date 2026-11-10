import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
vi.mock('@/composables/useViewerHistory', () => ({ useViewerHistory: () => ({ acquire: vi.fn(), release: () => Promise.resolve() }) }))
import MediaLightbox from '../cloud/MediaLightbox.vue'
import type { FileBrowserItem } from '../../api/filebrowser-client'
const items = ['first.jpg', 'second.jpg', 'clip.mp4'].map(name => ({ name, path: '/' + name, isDir: false }) as FileBrowserItem)
const mounted: ReturnType<typeof mount>[] = []
async function viewer(extra = {}) {
  const w = mount(MediaLightbox, { props: { items, startIndex: 0, show: true, fetchBlobUrl: vi.fn(async (p: string) => 'blob:' + p), ...extra }, attachTo: document.body })
  mounted.push(w); await flushPromises(); return w
}
const button = (name: string) => document.querySelector(`[aria-label="${name}"]`) as HTMLButtonElement
beforeEach(() => { URL.revokeObjectURL = vi.fn() })
afterEach(() => { mounted.forEach(w => w.unmount()); mounted.length = 0; document.body.innerHTML = ''; vi.restoreAllMocks() })
describe('mobile media viewer', () => {
  it('swipes photos in both directions without turning vertical or pinch gestures into navigation', async () => {
    await viewer()
    const swipe = async (dx: number, dy = 0, pinch = false) => {
      const img = document.querySelector('img')!
      const fire = (type: string, touches: unknown[], changedTouches: unknown[] = []) => {
        const event = new Event(type, { bubbles: true, cancelable: true })
        Object.assign(event, { touches, changedTouches })
        img.dispatchEvent(event)
      }
      fire('touchstart', [{ clientX: 200, clientY: 200 }])
      if (pinch) fire('touchmove', [{ clientX: 180, clientY: 200 }, { clientX: 240, clientY: 200 }])
      fire('touchend', [], [{ clientX: 200 + dx, clientY: 200 + dy }])
      await flushPromises()
    }
    await swipe(-100)
    expect(document.querySelector('img')?.getAttribute('src')).toBe('blob:/second.jpg')
    await swipe(100)
    expect(document.querySelector('img')?.getAttribute('src')).toBe('blob:/first.jpg')
    await swipe(-10)
    await swipe(-60, 120)
    await swipe(-100, 0, true)
    expect(document.querySelector('img')?.getAttribute('src')).toBe('blob:/first.jpg')
  })
  it('opens the selected document without fetching, framing, or executing its contents', async () => {
    const fetchBlobUrl = vi.fn()
    const downloadFile = vi.fn(async () => {})
    const documentItem = { name: 'invoice.html', path: '/invoice.html', isDir: false, type: 'text/html' } as FileBrowserItem
    await viewer({ items: [items[0]!, documentItem], startIndex: 1, fetchBlobUrl, downloadFile })
    expect(document.querySelector('.lightbox-file-name')?.textContent).toBe('invoice.html')
    expect(document.querySelector('.lightbox-frameless')).toBeTruthy()
    expect(document.querySelector('.lightbox-back')).toBeNull()
    expect(document.querySelector('iframe, object, embed')).toBeNull()
    expect(fetchBlobUrl).not.toHaveBeenCalled()
    ;(document.querySelector('.lightbox-file-details button') as HTMLButtonElement).click()
    await flushPromises()
    expect(downloadFile).toHaveBeenCalledWith('/invoice.html', expect.any(AbortSignal))
  })
  it('uses a catalog MIME when a peer media filename has no extension', async () => {
    await viewer({ items: [{ ...items[0], name: 'Movie', type: 'video/mp4' }], streamUrl: async () => '/api/peer-content/peer/movie' })
    expect(document.querySelector('video')?.getAttribute('src')).toBe('/api/peer-content/peer/movie')
  })
  it('requests fullscreen on the whole viewer for photos and exits it', async () => {
    await viewer()
    const backdrop = document.querySelector('.lightbox-backdrop') as HTMLElement
    const request = vi.fn(async () => {})
    backdrop.requestFullscreen = request
    button('Fullscreen').click(); await flushPromises()
    expect(request).toHaveBeenCalledOnce()
    expect(button('Exit fullscreen')).toBeTruthy()
    Object.defineProperty(document, 'fullscreenElement', { configurable: true, value: backdrop })
    document.exitFullscreen = vi.fn(async () => {})
    button('Exit fullscreen').click(); await flushPromises()
    expect(document.exitFullscreen).toHaveBeenCalledOnce()
    Object.defineProperty(document, 'fullscreenElement', { configurable: true, value: null })
  })
  it('offers an exit when an embedded browser denies native fullscreen', async () => {
    await viewer()
    const backdrop = document.querySelector('.lightbox-backdrop') as HTMLElement
    backdrop.requestFullscreen = vi.fn(async () => { throw new Error('Denied') })
    button('Fullscreen').click(); await flushPromises()
    expect(backdrop.classList.contains('lightbox-expanded')).toBe(true)
    button('Exit fullscreen').click(); await flushPromises()
    expect(backdrop.classList.contains('lightbox-expanded')).toBe(false)
  })
  it('uses the Safari video fullscreen fallback', async () => {
    await viewer({ startIndex: 2 })
    expect(document.querySelector('.lightbox-frameless')).toBeTruthy()
    expect(document.querySelector('.lightbox-video-view')).toBeTruthy()
    expect(document.querySelector('.lightbox-back')).toBeNull()
    const video = document.querySelector('video')! as HTMLVideoElement & { webkitEnterFullscreen: () => void }
    video.webkitEnterFullscreen = vi.fn()
    button('Fullscreen').click(); await flushPromises()
    expect(video.webkitEnterFullscreen).toHaveBeenCalledOnce()
    expect(video.hasAttribute('playsinline')).toBe(true)
  })
  it('shows decode errors instead of leaving a broken video and can retry', async () => {
    const streamUrl = vi.fn(async () => 'https://example.test/clip.mp4')
    await viewer({ startIndex: 2, streamUrl })
    document.querySelector('video')!.dispatchEvent(new Event('error')); await flushPromises()
    expect(document.querySelector('video')).toBeNull()
    expect(document.querySelector('[role="alert"]')?.textContent).toContain('Unable to load')
    ;(document.querySelector('.lightbox-retry') as HTMLButtonElement).click(); await flushPromises()
    expect(streamUrl).toHaveBeenCalledTimes(2)
    expect(document.querySelector('video')).toBeTruthy()
  })
  it('ignores a late fetch from the previous photo and revokes its blob', async () => {
    let resolveFirst!: (url: string) => void
    const fetchBlobUrl = vi.fn((path: string) => path === '/first.jpg' ? new Promise<string>(resolve => { resolveFirst = resolve }) : Promise.resolve('blob:second'))
    await viewer({ fetchBlobUrl })
    button('Next file').click(); await flushPromises()
    resolveFirst('blob:stale'); await flushPromises()
    expect(document.querySelector('img')?.getAttribute('src')).toBe('blob:second')
    expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:stale')
  })
  it('routes viewer download through the authenticated callback and aborts on item change', async () => {
    let signal!: AbortSignal
    const downloadFile = vi.fn((_path: string, s: AbortSignal) => { signal = s; return new Promise<void>((_resolve, reject) => s.addEventListener('abort', () => reject(new DOMException('Cancelled', 'AbortError')))) })
    await viewer({ downloadFile, downloadUrl: () => '/unsafe-raw-link' })
    button('Actions for first.jpg').click(); await flushPromises()
    expect(document.querySelector('.file-actions-panel a')).toBeNull()
    const download = Array.from(document.querySelectorAll<HTMLButtonElement>('.file-actions-panel button')).find(b => b.textContent === 'Download')!
    download.click(); await flushPromises()
    expect(downloadFile).toHaveBeenCalledWith('/first.jpg', expect.any(AbortSignal))
    button('Next file').click(); await flushPromises()
    expect(signal.aborted).toBe(true)
    expect(button('Actions for second.jpg')).toBeTruthy()
  })
  it('stops a streamed video when the modal unmounts', async () => {
    const w = await viewer({ startIndex: 2, streamUrl: async () => '/api/peer-content/peer/movie' })
    const video = document.querySelector('video')!
    const pause = vi.spyOn(video, 'pause')
    w.unmount(); mounted.splice(mounted.indexOf(w), 1)
    expect(pause).toHaveBeenCalled()
    expect(video.getAttribute('src')).toBeNull()
  })
  it('stops playback when a persistent viewer is hidden without unmounting', async () => {
    const w = await viewer({ startIndex: 2 })
    const video = document.querySelector('video')!
    const pause = vi.spyOn(video, 'pause')
    await w.setProps({ show: false })
    expect(pause).toHaveBeenCalled()
    expect(video.getAttribute('src')).toBeNull()
  })
  it('restores focus and page scrolling after closing', async () => {
    const origin = document.createElement('button'); document.body.append(origin); origin.focus()
    document.body.style.overflow = 'auto'
    const w = await viewer()
    expect(document.body.style.overflow).toBe('hidden')
    w.unmount(); mounted.splice(mounted.indexOf(w), 1)
    expect(document.activeElement).toBe(origin)
    expect(document.body.style.overflow).toBe('auto')
  })
})
