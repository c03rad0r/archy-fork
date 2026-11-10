import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import VideoPlayerOverlay from '../../../../aiui/packages/app/src/components/player/VideoPlayerOverlay.vue'
import { useVideoPlayerStore } from '@aiui/app/stores/videoPlayer'
const youtube = vi.hoisted(() => ({ create: vi.fn() }))
vi.mock('@aiui/app/runtime', () => ({ isNativeUI: () => true, uiTeleportTarget: () => 'body' }))
vi.mock('@aiui/app/services/youtubeSandbox', () => ({ createYouTubeSandbox: youtube.create }))
let wrapper: VueWrapper<any>
let play: ReturnType<typeof vi.spyOn>, pause: ReturnType<typeof vi.spyOn>, load: ReturnType<typeof vi.spyOn>
beforeEach(() => {
  setActivePinia(createPinia())
  play = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue(undefined)
  pause = vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(() => {})
  load = vi.spyOn(HTMLMediaElement.prototype, 'load').mockImplementation(() => {})
  youtube.create.mockReset()
  wrapper = mount(VideoPlayerOverlay, { global: { stubs: { teleport: true } } })
})
afterEach(() => { wrapper.unmount(); vi.restoreAllMocks() })
async function open(url='/content/existing-owned-film') { useVideoPlayerStore().open(url, 'Existing film'); await flushPromises() }
describe('AIUI native video playback', () => {
  it('plays same-origin library video inline with working pause and seek controls', async () => {
    await open()
    const video = wrapper.get('video').element as HTMLVideoElement
    expect(video.src).toBe(new URL('/content/existing-owned-film', location.origin).href)
    expect(video.playsInline).toBe(true); expect(play).toHaveBeenCalledTimes(1); expect(youtube.create).not.toHaveBeenCalled()
    Object.defineProperty(video, 'duration', { configurable: true, value: 120 })
    video.dispatchEvent(new Event('playing')); await flushPromises()
    await wrapper.get('[aria-label="Play or pause"]').trigger('click'); expect(pause).toHaveBeenCalledTimes(1)
    video.dispatchEvent(new Event('pause')); await flushPromises()
    await wrapper.get('[aria-label="Play or pause"]').trigger('click'); expect(play).toHaveBeenCalledTimes(2)
    await vi.waitFor(() => expect(wrapper.text()).toContain('2:00'))
    video.currentTime = 25; await vi.waitFor(() => expect(wrapper.text()).toContain('0:25'))
    await wrapper.get('[aria-label="Forward 10 seconds"]').trigger('click'); expect(video.currentTime).toBe(35)
  })
  it('releases media on close and ignores events from the disposed element', async () => {
    await open(); const video = wrapper.get('video').element as HTMLVideoElement
    await wrapper.get('[aria-label="Close video player"]').trigger('click'); await flushPromises()
    expect(pause).toHaveBeenCalled(); expect(load).toHaveBeenCalled(); expect(video.hasAttribute('src')).toBe(false)
    expect(wrapper.find('video').exists()).toBe(false); expect(useVideoPlayerStore().isOpen).toBe(false)
    video.dispatchEvent(new Event('error')); expect(wrapper.find('[role="alert"]').exists()).toBe(false)
  })
  it('switches sources while open and releases the current media on unmount', async () => {
    await open(); const old = wrapper.get('video').element as HTMLVideoElement
    await open('/api/peer-content/peer/owned-id'); const current = wrapper.get('video').element as HTMLVideoElement
    expect(current).not.toBe(old); expect(old.hasAttribute('src')).toBe(false); expect(current.src).toContain('/api/peer-content/peer/owned-id')
    wrapper.unmount(); expect(current.hasAttribute('src')).toBe(false)
  })
  it('keeps manual playback available when autoplay is blocked', async () => {
    play.mockRejectedValueOnce(new DOMException('Blocked', 'NotAllowedError')); await open()
    expect(wrapper.find('video').exists()).toBe(true); expect(wrapper.find('[role="alert"]').exists()).toBe(false)
    await wrapper.get('[aria-label="Play or pause"]').trigger('click'); expect(play).toHaveBeenCalledTimes(2)
  })
  it('reports a real media load failure without leaving buffering active', async () => {
    await open(); wrapper.get('video').element.dispatchEvent(new Event('error')); await flushPromises()
    expect(wrapper.get('[role="alert"]').text()).toBe('This video could not be loaded.'); expect(wrapper.find('.video-stage .animate-spin').exists()).toBe(false)
  })
  it.each(['javascript:alert(1)', 'data:video/mp4;base64,AAAA', 'https://foreign.invalid/content/video', '/rpc/v1', 'https://foreign.invalid/watch?v=dQw4w9WgXcQ'])('rejects unsupported source %s', async url => {
    await open(url); expect(wrapper.find('video').exists()).toBe(false); expect(youtube.create).not.toHaveBeenCalled()
    expect(wrapper.get('[role="alert"]').text()).toBe('This video source is not supported.')
  })
  it('retains the YouTube sandbox and destroys it when changing to local media', async () => {
    const destroy = vi.fn(); youtube.create.mockReturnValue({ destroy, getCurrentTime: () => 0, getDuration: () => 0 })
    await open('https://www.youtube.com/watch?v=dQw4w9WgXcQ')
    expect(youtube.create).toHaveBeenCalledWith(expect.any(HTMLElement), 'dQw4w9WgXcQ', expect.any(Object)); expect(wrapper.find('video').exists()).toBe(false)
    await open(); expect(destroy).toHaveBeenCalledOnce(); expect(wrapper.find('video').exists()).toBe(true)
  })
})
