import { describe, expect, it, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { defineComponent, h, ref } from 'vue'
import { cloudSources } from '@/api/cloud-sources'
import { useSourceThumbnail } from '../useSourceThumbnail'

vi.mock('@/api/cloud-sources', () => ({ cloudSources: { stream: vi.fn(), release: vi.fn() } }))

describe('Immich thumbnail handle budget', () => {
  it('prepares only visible cards and releases their handle on exit', async () => {
    let report!: (visible: boolean) => void
    const observe = vi.fn(), disconnect = vi.fn()
    vi.stubGlobal('IntersectionObserver', class {
      constructor(callback: IntersectionObserverCallback) {
        report = visible => callback([{ isIntersecting: visible } as IntersectionObserverEntry], this as unknown as IntersectionObserver)
      }
      observe = observe
      disconnect = disconnect
    })
    vi.mocked(cloudSources.stream).mockResolvedValue('/api/blob/cloud-source/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa')
    vi.mocked(cloudSources.release).mockResolvedValue({})
    const component = defineComponent({ setup() {
      const host = ref<HTMLElement | null>(null)
      const item = ref({ path: '/@sources/id/file', name: 'photo.jpg', isDir: false, source: { preview: true } })
      const url = useSourceThumbnail(item as never, host)
      return () => h('div', { ref: host, 'data-url': url.value })
    } })
    const wrapper = mount(component)
    await flushPromises()
    expect(observe).toHaveBeenCalledOnce()
    expect(cloudSources.stream).not.toHaveBeenCalled()
    report(true); await flushPromises()
    expect(cloudSources.stream).toHaveBeenCalledOnce()
    report(false); await flushPromises()
    expect(cloudSources.release).toHaveBeenCalledWith('/api/blob/cloud-source/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa')
    wrapper.unmount()
    vi.unstubAllGlobals()
  })
})
