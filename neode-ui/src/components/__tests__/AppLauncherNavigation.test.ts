import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia, disposePinia, type Pinia } from 'pinia'
import { nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AppLauncherOverlay from '../AppLauncherOverlay.vue'
import { useAppLauncherStore } from '@/stores/appLauncher'

// Only external effects are inert; both the launcher store and overlay are real.
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn(() => { throw new Error('Unexpected RPC') }) } }))
vi.mock('@/api/remote-relay', () => ({ requestExternalOpen: vi.fn(() => false) }))
vi.mock('@/router', () => ({ default: { push: vi.fn(), currentRoute: { value: { fullPath: '/dashboard' } } } }))
vi.mock('@/composables/useLightningRequired', () => ({ useLightningRequired: () => ({}) }))

describe('custom launcher navigation ownership', () => {
  let wrapper: VueWrapper
  let pinia: Pinia
  let store: ReturnType<typeof useAppLauncherStore>
  const first = 'https://first.invalid/'
  const second = 'https://second.invalid/'
  const iframe = () => document.querySelector('iframe')
  const loading = () => document.querySelector('app-loading-screen-stub')
  async function open(url: string) {
    store.open({ url, title: 'Custom app' })
    await nextTick()
  }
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
    wrapper?.unmount()
    disposePinia(pinia)
    vi.clearAllTimers()
    vi.useRealTimers()
  })
  it('does not restart the same URL or erase its slow-load feedback on repeated taps', async () => {
    await open(first)
    const current = iframe()!
    await vi.advanceTimersByTimeAsync(10000)
    await open(first)
    expect(iframe()).toBe(current)
    await vi.advanceTimersByTimeAsync(5000)
    await nextTick()
    expect(document.querySelector('[role="status"]')?.textContent).toContain('taking longer')
    await open(first)
    expect(iframe()).toBe(current)
    expect(document.querySelector('[role="status"]')).not.toBeNull()
  })
  it('cancels the previous content check when navigating to another URL', async () => {
    await open(first)
    iframe()!.dispatchEvent(new Event('load'))
    await nextTick()
    await vi.advanceTimersByTimeAsync(1000)
    await open(second)
    const current = iframe()!
    // Deterministic same-origin empty document: an old content check would
    // incorrectly mark this still-pending new navigation blocked.
    const pendingDocument = document.implementation.createHTMLDocument('pending')
    Object.defineProperty(pendingDocument.body, 'innerText', { value: '' })
    Object.defineProperty(current, 'contentDocument', { value: pendingDocument })
    await vi.advanceTimersByTimeAsync(1000)
    await nextTick()
    expect(iframe()).toBe(current)
    expect(loading()).not.toBeNull()
  })
  it('ignores a closed frame after reopening the same URL', async () => {
    await open(first)
    const previous = iframe()!
    store.close()
    await nextTick()
    await open(first)
    const current = iframe()!
    previous.dispatchEvent(new Event('error'))
    await nextTick()
    expect(iframe()).toBe(current)
    expect(loading()).not.toBeNull()
  })
  it('ignores late load and error events from a replaced frame', async () => {
    await open(first)
    const previous = iframe()!
    await open(second)
    const current = iframe()!
    // A superseded frame must not mark the current navigation loaded/failed.
    previous.dispatchEvent(new Event('load'))
    previous.dispatchEvent(new Event('error'))
    await nextTick()
    expect(iframe()).toBe(current)
    expect(loading()).not.toBeNull()
    current.dispatchEvent(new Event('load'))
    await nextTick()
    expect(loading()).toBeNull()
  })
  it('starts a replacement after the previous navigation failed instead of keeping its blocked state', async () => {
    await open(first)
    iframe()!.dispatchEvent(new Event('error'))
    await nextTick()
    expect(iframe()).toBeNull()
    expect(document.body.textContent).toContain("Can't display in frame")
    await open(second)
    expect(iframe()?.getAttribute('src')).toBe(second)
    expect(loading()).not.toBeNull()
    expect(document.body.textContent).not.toContain("Can't display in frame")
  })
})
