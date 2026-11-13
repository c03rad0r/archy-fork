import { mount, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest'
import CompanionIntroOverlay from '../CompanionIntroOverlay.vue'
import { companionIntroRequested, openCompanionIntro } from '@/composables/useCompanionIntro'

vi.mock('qrcode', () => ({ toDataURL: vi.fn().mockResolvedValue('data:image/png;base64,fixture') }))
vi.mock('@/utils/openExternal', () => ({ isCompanionApp: () => false }))
vi.mock('@/composables/useDemoIntro', () => ({ IS_DEMO: false, DEMO_PASSWORD: '' }))
vi.mock('@/composables/useCompanionRelease', async () => {
  const { ref } = await import('vue')
  return { companionRelease: ref({ versionName: 'fixture', versionCode: 1 }), loadCompanionRelease: vi.fn().mockResolvedValue(undefined) }
})
vi.mock('@/stores/server', () => ({ useServerStore: () => ({}) }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))

describe('manual companion offer', () => {
  let wrapper: VueWrapper
  beforeEach(() => { vi.useFakeTimers(); localStorage.clear(); companionIntroRequested.value = false })
  afterEach(() => { wrapper?.unmount(); vi.useRealTimers() })
  function render() { wrapper = mount(CompanionIntroOverlay, { global: { stubs: { Teleport: true, Transition: false } } }) }

  it('does not cover Cloud or payment flows after login, regardless of elapsed time', async () => {
    render(); await nextTick(); await vi.advanceTimersByTimeAsync(15000)
    expect(wrapper.find('[aria-label="Close companion modal"]').exists()).toBe(false)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('opens from the explicit dashboard action and stays closed after dismissal', async () => {
    render(); await nextTick()
    openCompanionIntro(); await nextTick()
    expect(wrapper.find('[aria-label="Close companion modal"]').exists()).toBe(true)
    await wrapper.get('[aria-label="Close companion modal"]').trigger('click')
    await vi.advanceTimersByTimeAsync(15000)
    expect(wrapper.find('[aria-label="Close companion modal"]').exists()).toBe(false)
  })
})
