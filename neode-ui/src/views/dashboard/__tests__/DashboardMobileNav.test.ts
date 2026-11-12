import { mount } from '@vue/test-utils'
import { nextTick, reactive } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import DashboardMobileNav from '../DashboardMobileNav.vue'

const state = vi.hoisted(() => ({ launcher: null as any }))
vi.mock('@/stores/appLauncher', () => ({ useAppLauncherStore: () => state.launcher }))
vi.mock('@/stores/uiMode', () => ({ useUIModeStore: () => ({ isEasy: false, isChat: false }) }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/router/dashboardWarmup', () => ({ scheduleDashboardWarmup: () => vi.fn() }))
vi.mock('@/composables/usePendingNavigation', async () => {
  const { ref } = await import('vue')
  return { usePendingNavigation: () => ref(null) }
})
vi.mock('vue-router', () => ({
  useRoute: () => ({ path: '/dashboard/discover', name: 'discover', query: {} }),
  useRouter: () => ({ push: vi.fn(), resolve: (to: any) => ({ fullPath: typeof to === 'string' ? to : `${to.path}?tab=${to.query.tab}` }) }),
  RouterLink: { template: '<a><slot /></a>' },
}))

describe('mobile navigation clearance across app sessions', () => {
  let height = 72
  const observers: Array<{ callback: () => void; disconnect: ReturnType<typeof vi.fn> }> = []
  beforeEach(() => {
    vi.useFakeTimers()
    state.launcher = reactive({ panelAppId: null })
    height = 72
    observers.length = 0
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(() => height)
    vi.stubGlobal('ResizeObserver', class {
      disconnect = vi.fn()
      observe = vi.fn()
      constructor(callback: () => void) { observers.push({ callback, disconnect: this.disconnect }) }
    })
  })
  afterEach(() => {
    vi.clearAllTimers()
    vi.useRealTimers()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    document.documentElement.style.removeProperty('--mobile-tab-bar-height')
  })
  const clearance = () => document.documentElement.style.getPropertyValue('--mobile-tab-bar-height')

  it('restores measured space without a route change after closing an app', async () => {
    const wrapper = mount(DashboardMobileNav, { props: { showZoomIn: false } })
    await nextTick()
    // The approved floating navigation adds a 12px gap below its measured height.
    expect(clearance()).toBe('84px')
    state.launcher.panelAppId = 'node-demo-v4v'
    await nextTick()
    expect(wrapper.find('[data-mobile-tab-bar]').exists()).toBe(false)
    expect(clearance()).toBe('')
    expect(observers[0]!.disconnect).toHaveBeenCalledOnce()
    height = 88
    state.launcher.panelAppId = null
    await nextTick()
    expect(wrapper.find('[data-mobile-tab-bar]').exists()).toBe(true)
    expect(clearance()).toBe('100px')
    height = 104
    observers[observers.length - 1]!.callback()
    expect(clearance()).toBe('116px')
    wrapper.unmount()
    expect(observers[observers.length - 1]!.disconnect).toHaveBeenCalledOnce()
  })

  it('does not reserve a visible navigation height on desktop', async () => {
    height = 0
    const wrapper = mount(DashboardMobileNav, { props: { showZoomIn: false } })
    await nextTick()
    expect(clearance()).toBe('')
    wrapper.unmount()
  })
})
