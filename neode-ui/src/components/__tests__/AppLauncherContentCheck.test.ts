import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia, disposePinia, type Pinia } from 'pinia'
import { nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AppLauncherOverlay from '../AppLauncherOverlay.vue'
import { useAppLauncherStore } from '@/stores/appLauncher'

vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn(() => { throw new Error('Unexpected RPC') }) } }))
vi.mock('@/api/remote-relay', () => ({ requestExternalOpen: vi.fn(() => false) }))
vi.mock('@/router', () => ({ default: { push: vi.fn(), currentRoute: { value: { fullPath: '/dashboard' } } } }))
vi.mock('@/composables/useLightningRequired', () => ({ useLightningRequired: () => ({}) }))

describe('delayed launcher content-check ownership', () => {
  let wrapper: VueWrapper
  let pinia: Pinia
  let store: ReturnType<typeof useAppLauncherStore>
  const iframe = () => document.querySelector('iframe')!
  beforeEach(() => {
    vi.useFakeTimers()
    localStorage.clear()
    pinia = createPinia()
    setActivePinia(pinia)
    store = useAppLauncherStore()
    wrapper = mount(AppLauncherOverlay, { global: { plugins: [pinia], stubs: {
      Teleport: false, Transition: true, AppLoadingScreen: true,
      NostrSignConsent: true, NostrIdentityPicker: true, PaymentSuccessPane: true,
      MediaRegistrationConsent: true, RentalPurchaseConsent: true,
    } } })
  })
  afterEach(() => {
    store.close()
    wrapper.unmount()
    disposePinia(pinia)
    vi.restoreAllMocks()
    vi.clearAllTimers()
    vi.useRealTimers()
  })
  async function open(url = 'https://first.invalid/') {
    store.open({ url, title: 'Custom app' })
    await nextTick()
  }
  function emptyDocument(frame: HTMLIFrameElement) {
    const doc = document.implementation.createHTMLDocument('pending')
    Object.defineProperty(doc.body, 'innerText', { value: '' })
    const read = vi.fn(() => doc)
    Object.defineProperty(frame, 'contentDocument', { get: read })
    return read
  }
  function captureCheck() {
    const timer = vi.spyOn(globalThis, 'setTimeout')
    iframe().dispatchEvent(new Event('load'))
    const check = timer.mock.calls.find(call => call[1] === 2000)![0] as () => void
    timer.mockRestore()
    return check
  }

  it('cancels the previous timer and rejects an already-queued check on the same frame', async () => {
    await open()
    const frame = iframe()
    const stale = captureCheck()
    await nextTick()
    const count = vi.getTimerCount()
    await vi.advanceTimersByTimeAsync(500)
    frame.dispatchEvent(new Event('load'))
    await nextTick()
    expect(vi.getTimerCount()).toBe(count)
    const read = emptyDocument(frame)
    stale()
    await nextTick()
    expect(read).not.toHaveBeenCalled()
    expect(iframe()).toBe(frame)
    // The current check must also avoid inspecting a cross-origin document.
    await vi.advanceTimersByTimeAsync(2000)
    expect(read).not.toHaveBeenCalled()
    expect(document.querySelector('iframe')).toBe(frame)
    expect(document.body.textContent).not.toContain("Can't display in frame")
  })

  it.each(['replacement', 'reopen'] as const)('rejects queued checks before reading a %s frame', async action => {
    await open()
    const stale = captureCheck()
    if (action === 'reopen') {
      store.close()
      await nextTick()
      await open()
    } else {
      await open('https://second.invalid/')
    }
    const current = iframe()
    const read = emptyDocument(current)
    stale()
    await nextTick()
    expect(read).not.toHaveBeenCalled()
    expect(iframe()).toBe(current)
    expect(document.querySelector('app-loading-screen-stub')).not.toBeNull()
  })
})
