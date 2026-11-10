import { flushPromises, shallowMount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import Apps from '../../Apps.vue'
import { fetchPackageCredentials } from '@/api/packageCredentials'
import { useAppLauncherStore } from '@/stores/appLauncher'

vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('@/api/packageCredentials', () => ({ fetchPackageCredentials: vi.fn() }))
vi.mock('vue-router', () => ({
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useRoute: () => ({ query: {}, params: {} }),
  RouterLink: { template: '<a><slot /></a>' },
}))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/stores/app', () => ({
  useAppStore: () => ({
    packages: {
      filebrowser: {
        state: 'running',
        manifest: { id: 'filebrowser', title: 'File Browser', version: '1.0',
          description: { short: '', long: '' }, interfaces: { main: { ui: true } } },
        'static-files': { icon: '', license: '', instructions: '' },
      },
    },
    data: { 'server-info': { 'status-info': { 'containers-scanned': true } } },
    hasLoadedInitialData: true,
    isConnected: true,
  }),
}))

describe('Apps list credential launch policy', () => {
  let pinia: ReturnType<typeof createPinia>
  beforeEach(() => {
    vi.clearAllMocks()
    pinia = createPinia()
    setActivePinia(pinia)
    localStorage.clear()
    sessionStorage.clear()
    vi.stubGlobal('open', vi.fn())
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      unobserve() {}
      disconnect() {}
    })
    Object.defineProperty(window, 'innerWidth', { value: 1024, configurable: true })
    Object.defineProperty(window, 'location', { value: { hostname: '192.0.2.11' }, configurable: true })
  })
  afterEach(() => vi.unstubAllGlobals())

  async function launch() {
    const wrapper = shallowMount(Apps, {
      global: { plugins: [pinia], stubs: { teleport: true, BaseModal: false }, renderStubDefaultSlot: true },
    })
    // Exercise the mounted list's actual launch handler; child layout is stubbed.
    await (wrapper.vm as unknown as { launchApp(id: string): Promise<void> }).launchApp('filebrowser')
    await flushPromises()
    return wrapper
  }

  it.each([false, true, undefined])('honours launch policy %s without losing the card', async (prompt) => {
    vi.mocked(fetchPackageCredentials).mockResolvedValue({
      title: 'External client credentials', prompt_before_launch: prompt,
      credentials: [{ label: 'API key', value: 'synthetic-key', sensitive: true }],
    })
    const wrapper = await launch()
    expect(wrapper.text()).not.toContain('External client credentials')
    expect(fetchPackageCredentials).not.toHaveBeenCalled()
    expect(useAppLauncherStore(pinia).panelAppId).toBe('filebrowser')
    wrapper.unmount()
  })

  it.each(['empty', 'error'])('does not invent credentials after %s', async (mode) => {
    if (mode === 'empty') vi.mocked(fetchPackageCredentials).mockResolvedValue({ credentials: [] })
    else vi.mocked(fetchPackageCredentials).mockRejectedValue(new Error('Unavailable'))
    const wrapper = await launch()
    expect(wrapper.text()).not.toContain('synthetic-key')
    expect(useAppLauncherStore(pinia).panelAppId).toBe('filebrowser')
    wrapper.unmount()
  })
})
