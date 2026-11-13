import { describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import HomeRecentFiles from '../HomeRecentFiles.vue'

vi.mock('@/composables/useRecentFiles', async () => {
  const { ref } = await import('vue')
  const names = ['A very long portrait filename that must stay inside its icon.jpg', 'short.mp4', 'notes.pdf']
  return { recentFiles: ref(names.map((name, index) => ({
    key: `file:/Photos/${index}`, activity: 'opened', at: 1,
    item: { name, path: `/Photos/${index}`, size: 1, modified: '', isDir: false, type: 'file', extension: name.split('.').pop() },
  }))), rememberRecentFile: vi.fn() }
})
vi.mock('@/stores/cloud', () => ({ useCloudStore: () => ({}) }))
vi.mock('@/stores/cloudSources', () => ({ useCloudSourcesStore: () => ({ register: vi.fn() }) }))
vi.mock('@/composables/usePaidItemViewer', async () => {
  const { ref } = await import('vue')
  return { usePaidItemViewer: () => ({ error: ref(null), lightboxIndex: ref(null), lightboxItems: ref([]) }) }
})
vi.mock('@/composables/useAudioPlayer', () => ({ useAudioPlayer: () => ({ play: vi.fn() }) }))

describe('Home recent files labels', () => {
  it('shows each filename under its icon without widening the click target', () => {
    const wrapper = mount(HomeRecentFiles, { global: { stubs: { RecentFileThumbnail: true, MediaLightbox: true } } })
    const buttons = wrapper.findAll('[data-home-recent-files] > button')
    expect(buttons).toHaveLength(3)
    expect(buttons[0]!.attributes('aria-label')).toBe('Open A very long portrait filename that must stay inside its icon.jpg')
    for (const button of buttons) {
      expect(button.classes()).toContain('w-14')
      const label = button.get('span[aria-hidden="true"]')
      expect(label.classes()).toContain('w-14')
      expect(label.classes()).toContain('truncate')
      expect(label.text()).toBe(button.attributes('aria-label')!.slice(5))
    }
    wrapper.unmount()
  })
})
