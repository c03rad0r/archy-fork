import { mount } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import FileGrid from '../FileGrid.vue'

vi.mock('@/directives/scrollFade', () => ({ vScrollFade: { mounted() {} } }))
vi.mock('../FileCard.vue', () => ({ default: { template: '<div />' } }))
vi.mock('../FileCardGrid.vue', () => ({ default: { template: '<div />' } }))

describe('Cloud folder empty state', () => {
  it('fills the available mobile folder area with readable centered copy', () => {
    const wrapper = mount(FileGrid, { props: { items: [], loading: false } })
    const content = wrapper.find('.cloud-files-scroll > div')
    expect(content.classes()).toContain('min-h-full')
    const empty = content.find('div')
    expect(empty.classes()).toContain('flex-1')
    expect(empty.classes()).toContain('justify-center')
    expect(empty.find('svg').classes()).toContain('text-white/50')
    expect(empty.find('p').classes()).toContain('text-white/80')
    wrapper.unmount()
  })

  it('does not stretch loading placeholders as an empty folder', () => {
    const wrapper = mount(FileGrid, { props: { items: [], loading: true } })
    expect(wrapper.find('.cloud-files-scroll > div').classes()).not.toContain('min-h-full')
    wrapper.unmount()
  })
})
