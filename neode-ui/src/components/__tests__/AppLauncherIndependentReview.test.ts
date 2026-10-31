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

  it('keeps loaded useful content visible on repeated taps and title changes', async () => {
    await open(first)
    const current = iframe()!
    current.dispatchEvent(new Event('load'))
    await nextTick()
    store.open({ url: first, title: 'Another custom title' })
    await nextTick()
    expect(iframe()).toBe(current)
    expect(loading()).toBeNull()
  })
  it('cancels every delayed content check after multiple loads then URL replacement', async () => {
    await open(first)
    iframe()!.dispatchEvent(new Event('load'))
    await vi.advanceTimersByTimeAsync(500)
    iframe()!.dispatchEvent(new Event('load'))
    await nextTick()
    await open(second)
    const current = iframe()!
    const pendingDocument = document.implementation.createHTMLDocument('pending')
    Object.defineProperty(pendingDocument.body, 'innerText', { value: '' })
    Object.defineProperty(current, 'contentDocument', { value: pendingDocument })
    await vi.advanceTimersByTimeAsync(1500)
    await nextTick()
    expect(iframe()).toBe(current)
    expect(loading()).not.toBeNull()
    expect(document.body.textContent).not.toContain("Can't display in frame")
  })
  it('cancels every delayed content check after multiple loads then close/reopen', async () => {
    await open(first)
    iframe()!.dispatchEvent(new Event('load'))
    await vi.advanceTimersByTimeAsync(500)
    iframe()!.dispatchEvent(new Event('load'))
    store.close()
    await nextTick()
    await open(first)
    const current = iframe()!
    const pendingDocument = document.implementation.createHTMLDocument('pending')
    Object.defineProperty(pendingDocument.body, 'innerText', { value: '' })
    Object.defineProperty(current, 'contentDocument', { value: pendingDocument })
    await vi.advanceTimersByTimeAsync(1500)
    await nextTick()
    expect(iframe()).toBe(current)
    expect(loading()).not.toBeNull()
  })
})
